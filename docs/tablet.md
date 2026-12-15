# Tablet UI: Slint on quill

## Crates

| Crate | Role |
|---|---|
| `quill-sys` | Raw FFI for quill's C ABI (`src/quill.h`). Links `libquill.so` only for `aarch64-linux` with `QUILL_LIB_DIR` set. |
| `quill` | Safe wrapper: one exclusive `Quill` handle, `buffer_mut()` (BGRX32), `swap(Rect, Waveform)`. |
| `nib-system` | Frontlight and battery (sysfs) and suspend (systemd-logind via `zbus`, `logind` feature), each behind a trait with fakes for the simulator. |
| `nib-render` | Drawing nib's files, shared with the server (its web previews): the pixel format and rectangles (`pixel.rs`, `geom.rs`), strokes and the rasteriser (`ink.rs`), the `.ink` and notes formats (`notebook.rs`, `notes.rs`), previews (`preview.rs`) and, with the `documents` feature, PDF, EPUB and image pages through MuPDF (`document.rs`, `epub.rs`). No Slint except `Bgrx`'s target-pixel impl (`slint` feature). The sample documents tests use are in its `src/testdata`. |
| `nib-tablet` | Slint app. `simulator` feature (default) shows a desktop window; `device` feature drives the panel via quill. It keeps nib-render's `geom`, `ink` and `pixel` at `crate::geom` and so on. |

## Pipeline (identical in simulator and on device)

1. `Display::poll_input` gives `InputEvent`s in panel pixels → Slint `WindowEvent`s (÷ scale factor 2).
2. `update_timers_and_animations()`.
3. `MinimalSoftwareWindow` (`ReusedBuffer`) renders straight into the panel buffer as `Bgrx` pixels.
4. Each dirty rect goes through `refresh::split`: it is cut into 32 px cells, and only the cells holding colour (a pixel whose
   channel spread is over 24) go out as `Refresh::Color`; the rest are `Refresh::Mono`. One coloured mark (the brand, a preview)
   must not send a whole page through the slow colour waveform.
5. Live ink goes out first, alone (`Refresh::Fast`, mode 0), at most once per `INK_FRAME` (20 ms). The rest of the frame goes out through `Display::present_all`
   as **one** update: on the device a single `quill_swap_regions` with a mode per rectangle (`Color` → mode 4,
   `Mono` → mode 3), as the stock UI does, so the panel doesn't run several updates one after the other.
   Drag and scroll frames are `Refresh::Scroll`: mode 2 (Animation), or `NIB_SCROLL_MODE`.
   The first frame uses `Waveform::ColorFull` to clear what xochitl left on the panel.
6. A frame that no input caused and that holds no ink (a preview arriving, the clock) waits up to 150 ms (`HOLD`
   in `event_loop.rs`) for others, so a burst of them is one refresh. Input flushes held updates at once.

File previews are grey (`previews.rs` greys whatever an app renders): a coloured card would put every list
repaint through the colour waveform.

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
                             # and nib-tablet (release, Cortex-A53) into target/tablet-dist, and the same
                             # as target/nib-tablet-bundle.tar.gz for nib-server's NIB_TABLET_BUNDLE
RMPP_HOST=root@<tablet-ip> scripts/tablet/deploy.sh --run 30   # upload (gzip over ssh) + 30 s takeover
```

A WSL that can't reach crates.io (some corporate networks) can build from crates vendored on Windows:
`cargo vendor --versioned-dirs C:\some\dir` there, then `NIB_VENDOR=/mnt/c/some/dir scripts/tablet/build.sh`, which
builds offline from it. Vendor again after `Cargo.lock` changes (sync added `tokio-tungstenite`).

`run-nib.sh` on the device stops xochitl, holds a wakelock, runs the app, and always restores xochitl.
nib lives in `/data/nib` (`deploy.sh`'s default, see "Starting at boot"); the log is `/data/nib/nib-tablet.log`, the
heartbeat `/data/nib/heartbeat.log` (kept to a megabyte or two: `/data` is 100 MB).

### Starting at boot

`boot.sh install` on the tablet makes nib start at every boot, in place of xochitl, and unlock the encrypted `/home`
itself with its own passcode screen; `boot.sh remove` undoes it, `boot.sh status` says which. What it does, and why:

- How `/home` is unlocked (read on the tablet, 2026-12-14): `keystore.service` sets up the key store (OP-TEE, PKCS#11,
  guarded by the device passcode), then `homecryptor.service` (a shell script) runs `homekey load`, which waits on
  `systemd-ask-password --keyname=userpin --id=homekey`. `pincode-rs login` checks a PIN read from stdin (one line:
  without its newline the right PIN is refused) against the key store, and caches it in root's keyring for a few
  seconds, but that doesn't release homekey's request. nib answers the request itself, as a systemd password agent
  (`nib_system::answer_asks`: the `ask.*` file in `/run/systemd/ask-password` with `Id=homekey`, `+<digits>` sent to
  its `Socket=`) once `login` said the PIN is right, retrying until the request is up; then the key loads, the disk is
  mapped, `home.mount` mounts it. `cargo build -p nib-system --example answer-ask` builds the same answer as a tool.
  xochitl runs before `/home` exists and pipes what its lock screen got to `pincode-rs`. `/data/passcode` holds only xochitl's
  attempt counter and lock time.
- So nib lives in `/data/nib`: `/data` is unencrypted, mounted early and kept by OS updates (they switch between the
  `root_a` and `root_b` slots). The root filesystem has 42 MB free and is replaced by each update, so only the units go
  there. `boot.sh install` copies the build from wherever it runs (e.g. an older install in `/home/root/nib`).
- `nib.service` (wanted by `multi-user.target`) has no default dependencies: those would order it after units that
  wait for `/home`. It starts after `data.mount`, D-Bus, logind, the display and `keystore.service`, makes
  `/run/nib/screen`, then runs `/data/nib/run-nib.sh 0`. xochitl gets a drop-in (`xochitl.service.d/zz-nib.conf`, from
  `xochitl-nib.conf`): ordered after nib, and skipped while `/run/nib/screen` exists. A skipped start isn't a failure,
  so its vendor `OnFailure=emergency.target` never fires. `run-nib.sh` removes the flag before every start of xochitl,
  `nib.service` removes it when it stops, and if `nib.service` fails, `OnFailure` starts xochitl.
- The passcode screen (`unlock.rs`, `UnlockWindow` in `ui/passcode.slint`): nib sees `/home` isn't mounted, and before
  anything else (everything it keeps is in `/home`) shows its mark, a box per digit and a number pad, in a small loop of
  its own (taps only, a quality refresh per change). The last digit (the length comes from `pincode-rs query current`)
  or Unlock hands the PIN to `pincode-rs login`; then "Unlocking…" until `/home` is mounted, and nib starts as usual,
  once NetworkManager is up (it keeps its state in `/home`, so it starts after the unlock). The digits stay in Rust.
  Wrong: "Try again", with a warning before the last try (`pincode-rs query remaining-pin-attempts`: multiple, single,
  none). Too many wrong ones lock the key store, and only the PUK opens it, which xochitl asks for.
- xochitl unlocks instead when no passcode is set, the key store is locked, `/home` doesn't mount within a minute of a
  right passcode, or "Unlock with xochitl" is tapped: nib exits with 76, and `run-nib.sh` starts xochitl, waits for
  `/home`, stops xochitl and starts nib.
- Left at the passcode screen for 10 minutes, the tablet turns off (`systemctl poweroff`): the wakelock keeps it from
  sleeping, and nothing else would. A long power press quits to xochitl, as everywhere.
- `/etc` is an overlay whose changes live in `/var/volatile` (tmpfs) and vanish at reboot, so `boot.sh` writes the
  units to the root filesystem's own `/etc`: remounted read-write for a moment, through a bind mount (the overlay
  hides it), then read-only again. It writes the live `/etc` too. An OS update replaces the root filesystem and drops
  them: xochitl is back, and `/data/nib/boot.sh install` puts them back.
- The boot counter the bootloader uses to fall back to the other slot is reset by `rm-reset-boot-count.service` at
  every clean shutdown, whether xochitl ran or not.
- Ways back to xochitl: quitting nib (a long power press); `touch /data/nib/USE_XOCHITL` to skip nib at boot;
  `systemctl stop nib.service`; `boot.sh remove`. A nib that dies at startup gives the panel back to xochitl;
  one that crashes after running a minute or more is started again, up to 5 times. Shutting down or rebooting
  (nib's own power-off included) doesn't start xochitl on the way.
- Settings > Passcode (`passcode_ui.rs`) shows how many digits the passcode has and changes it: the current one, the
  new one, the new one again, then `pincode-rs change --old <current>` with the new one on stdin, checked with a
  `login` of the new one. It runs on a thread; the dialog says "Changing…". Setting a first passcode is xochitl's.
  Simulator: `NIB_LOCKED=1 cargo run -p nib-tablet` shows the passcode screen first; the fake passcode is 1234.

### Updates

Once nib runs on the tablet and is signed in, new builds can come through the server instead of SSH:
`build.sh`, then `scripts/tablet/publish.sh` to a server running with `NIB_DEV_UPDATES=1` (`docs/server.md`, "Tablet
updates"), then Install under Settings > About.

- `build.sh` names each build (`NIB_BUILD`: commit, `-dirty`, UTC time). nib-tablet has it compiled in
  (`update::BUILD`), and the bundle has it in its `version` file, so About shows what runs and offers the server's
  build when the names differ. A build not made by `build.sh` is a "Development build" and is always offered one.
- Opening About asks the server (`update_ui.rs`). Install runs on a thread of its own (`update.rs`): it downloads the
  bundle, checks its SHA-256 against what the server described, unpacks it into `.update/` beside the running files,
  hard-links each file it replaces into `.previous/`, and renames the new files over the old ones, nib-tablet last.
  Renaming works while the old binary runs, and a bundle that doesn't unpack whole changes nothing. The library
  (`data/`) is never touched: a bundle may hold only plain names at its top level, none hidden.
- Then "Installed. Restarting…" shows for 1.5 s, the event loop saves everything, and nib exits with 75. `run-nib.sh`
  starts nib again rather than restoring xochitl. If the new build dies within a minute of that, `run-nib.sh` moves
  `.previous/` back and starts the old build, so a broken build never needs SSH to undo.
- The simulator checks for builds but doesn't install them.
- The first update needs this `run-nib.sh` on the tablet (deploy once over SSH): an older one would restore xochitl
  on exit 75 instead of restarting.
- An install first deletes the last update's `.previous/`: three builds (about 25 MB each) don't fit in `/data` with
  room to spare.

### Compiler settings

- `.cargo/config.toml`: `target-cpu=cortex-a53`, plus workarounds for A53 r0p4 errata 835769 (codegen)
  and 843419 (linker). rustc warns once per workspace crate that the 835769 feature is unstable.
- `[profile.release]`: fat LTO, `codegen-units = 1`, `opt-level = 3`, stripped.
- `libquill.so`: `-mcpu=cortex-a53` with both errata fixes.

### Firmware notes

- Tested on Codex Linux 6.0.112 (glibc 2.43, Qt 6.10.3). This firmware's `libqsgepaper.so` has
  `EPFramebuffer::swapBuffers(QRect, EPScreenMode, flags)`, with no `EPContentType` parameter.
  `quill-patches/0001` falls back to it. `EPScreenMode` is 0 Pen, 1 Mono, 2 Animation, 3 UI, 4 Content, 5 Sleep
  (from the library's enum strings); nib uses 0 for ink, 2 for drags, 3 for mono UI and 4 for colour.
- The rect swap is a wrapper: it copies `EPFramebuffer`'s own `EPScreenModeMap` (at `this+0x40`: seven `QRegion`s, one
  per mode, then a seven-int mode translation table), calls `setModeForRegion(rect, mode)` on the copy and calls
  `swapBuffers(QRegion, EPScreenModeMap, flags)`. `quill-patches/0002` does the same for many rects at once
  (`quill_swap_regions`). It checks the wrapper's instructions at +0x2c, +0x38 and +0x78 first and reports the region
  path unavailable if they differ (another firmware), and nib then swaps rect by rect. `NIB_NO_REGION_SWAP=1` forces
  rect by rect.
- `NIB_LOG_SWAPS=1` logs every swap (waveform, rect, share of the panel, time spent in the call) to `nib-tablet.log`.
  The call returns once the update is queued; the panel takes longer to finish it.

## Shell (`ui/*.slint`)

The UI is an app-of-apps shell called nib; its mark is a small triangle rotated 20° (`brand.slint`).
The chrome is monochrome so it stays crisp in fast refreshes. Colour is used only for the mark and for ink.
The layout is spacious and softly rounded (AGENTS.md rules 5 and 6). The font is Inter (`ui/fonts/`, SIL OFL), embedded in the binary.
The e-ink design rules are in `AGENTS.md`.

| File | What it holds |
| --- | --- |
| `theme.slint` | Design tokens (`Theme`), ink `Palette`, the `Entry` / `FileEntry` structs, the `Page` enum |
| `icons.slint` | `Icon`: stroked 24×24 line icons, picked by name. Mostly Heroicons outline v2.2.0 (MIT, notice in the file; round caps, stroke 1.5 of 24 scaled with the icon); the pen tools, page styles and shift keys are nib's own on the same grid |
| `widgets.slint` | `IconButton`, `TextButton`, `Card` (rounded, 2 px ink outline, no shadow), `ListRow`, `LevelBar`, `Toggle`, `BatteryGlyph` |
| `statusbar.slint` | Left: menu and wordmark, which open the sidebar. Centre: clock. Right: Wi-Fi and battery, which open quick actions |
| `quick.slint` | Quick actions pull-down, narrow and stacked: a 3×2 grid of icon-only tiles (Home, Wi-Fi → Settings > Wi-Fi, Settings, Sleep, full Refresh, Rotate), the frontlight bar, then one line each for battery and Wi-Fi |
| `sidebar.slint` | Left drawer: Home, My files, Quick sheet; views (Recent, Trash); Settings |
| `home.slint` | Date header, a sideways-scrolling row of app tiles, and the file explorer (grid or list) |
| `files.slint` | `FileBrowser` (thumbnail grid or list, scrolls vertically; pick marks while selecting) and `FilesPage` (header for browsing, selecting and the Trash; the action bar) |
| `manage.slint` | File management: the `Dropdown` (+ and sort menus), `NameDialog` (new folder, rename; on-screen keyboard), `MovePicker`, `ConfirmDialog`, `ActionBar` |
| `settings.slint` | Two panes: categories on the left, details on the right. Every category is live; Storage (`storage_ui.rs`) shows the disk's free space (`nib_system::disk_space`), the library by file type, and empties the Trash. No control does nothing: rows without one only tell |
| `account.slint` | Settings > Sync & account (`AccountPane`: signed out, waiting, the code with its QR code, signed in) and the server address dialog (`AccountServer`) |
| `apps/notebook/notebook.slint` | The notebook app: its state in the `NotebookUi` global, the page as the shell places it (`NotebookApp`), and its template picker (`NotebookOverlays`). The page is a full-screen sheet with ruled lines for the Ruled template. Tools are a one-cell strip in the top right. Collapsed, it is three cells: the current tool and colour, the move toggle, and the current layer's number (which opens the layer flyout). Open, its cells are: collapse, move, layer, brush, size, colour, eraser and exit. Layer, brush, size and colour open a flyout joined to the left of their cell. The brush flyout also has Select strokes and Select area. The size flyout has three presets and a button for the size dialog (log slider 5–5000 %, − / +, number pad). Exposes the canvas geometry and the two ink holes |
| `apps/notebook/reader.slint` | Reader menu for a document: two thin bars on the screen edges (top: Home, title; bottom: ‹ N / M ›, Aa, pen, sliders), the dropups above the bottom bar's buttons (go to page, font size, the progress line) and the font-size warning |
| `apps/notebook/templates.slint` | The "New notebook" picker: Blank (A4), Ruled (A4, 8 mm) and Infinite |
| `data.slint` | `Shell` global: launcher tiles (filled from the registered apps, then Files and Settings) and views; file lists filled from the library; the file types and + menu kinds the apps register |
| `app.slint` | `AppWindow`: page routing (`open(Entry)`, `open-file(FileEntry)`; files and app tiles go to Rust as `launch-file` / `launch-app`), each app's page and overlays, sleep screen |

- Shell pages (home, files, settings) have the status bar. Apps (notebook, placeholders) are full screen.
  A swipe down from the top edge opens quick actions anywhere, and its Home tile leaves the app.
- The notebook's page is always instantiated (and only hidden), so the canvas geometry is always valid.
  `canvas-live` is true only when the notebook is showing with no sidebar, quick panel, picker, size dialog or sleep screen.
  The tool strip and any open flyout are the ink holes (two rects): the pen never inks there.
  Otherwise Rust treats the canvas as empty, so the pen does not ink.
- Live today: battery, frontlight, the clock (device local time, UTC in the simulator), Sleep, and full Refresh.
  Wi-Fi is live too (see System services).
- Design review: `cargo test -p nib-tablet -- --ignored screenshots` renders every state to
  `target/screenshots/*.png` at half size.

## Apps

An app is a Rust module under `src/apps/<id>/` and a Slint folder under `ui/apps/<id>/`. The shell (library,
file browser, event loop) knows apps only through the registry in `src/apps/mod.rs`:

- `AppDef` (a `static`, listed in `APPS`): its id and name; the file types it opens (`FileType`: extension, label,
  icon, `edit`/`read`, card style `Sheet` or `Page`, whether the card shows a type badge); the kinds it adds to the
  + menu (`NewKind`); and three functions:
  - `preview(cx, item)`: the file's card picture. `Preview::Now` for something cheap (a notebook's strokes),
    `Preview::Later { key, render }` for slow work, which runs on the preview thread and is kept per
    `(path, key)`, or `None` for the type's icon. The shell greys whatever comes back.
  - `make(ui, kind, folder)`: the + menu picked one of its kinds (the notebook shows its template picker).
  - `start(ui, library)`: once at start-up. Binds the app's Slint callbacks and returns its `App`.
- `trait App`, driven by the event loop through an `AppCx` (the window, the library, the ink layer, the panel):
  `open(Launch)` (a file, or a launcher tile's name), `frame` (each turn while its page shows, before the frame is
  drawn: apply UI requests), `save(force)`, `follow_move` (a file it may have open was renamed or moved),
  `pen` (pen events, from the stroke's start), `surface` (what a finger at x, y is on: UI, a page to scroll, or a
  palm) and `scroll`; `open_files` (what sync must leave alone while its page shows) and `changed_on_disk` (sync
  replaced a file it may have loaded). `AppCx::page_turned(flash)` tells the loop the whole page changed.
- Its UI state is an exported Slint global (`NotebookUi`), so its Rust side never touches `AppWindow`'s
  properties. `app.slint` places its page (shown when `page == Page.app && app == "<id>"`) and its overlays.
- Launching: a file goes to the app its extension is registered to (`FileEntry.app`); a launcher tile whose id
  is an app's goes to it; any other tile shows the placeholder page. `LibraryUi::launch` sets `app` and
  `Page.app` and leaves the request for the loop, which calls `open`. Leaving the page saves the app.

To add one: write `src/apps/<id>/mod.rs` with its `APP` and `App`, add it to `APPS`; write
`ui/apps/<id>/<id>.slint` with its global and page component, place it in `app.slint` and export its global;
give its launcher tile in `data.slint` `kind: "app"` and the app's id.

The notebook (`src/apps/notebook/`): `file.rs` (notebooks in the library; the `.ink` format is nib-render's
`notebook.rs`), `run.rs` (the running app), `reader.rs` / `book.rs` (documents; pages and covers are drawn by
nib-render's `document.rs`) and `notes.rs` (notes on a document; the format is nib-render's `notes.rs`). The ink
layer itself (`drawing.rs`, nib-render's `ink.rs`) is the shell's: the notebook loads it, saves it and hands it the pen.

The Outline app (`src/apps/outline/`, `ui/apps/outline/`): an Outline wiki, through the nib server (see "Outline" in
`docs/server.md`), with no files of its own. One field searches (Outline's search) or asks (a model on the server
looks the answer up in the notes; it streams in, brought up to date at most every 0.7 s, with the step it is on as
the subtitle and the documents it read listed under it). Asking again from an answer is a follow-up. Home lists the
collections, a collection its documents (indented as they nest), and a document is laid out from the server's
blocks, with the documents it links to under it. Every page is a `Screen` on a stack: Back puts the last one back
as it was, scrolled where it was (`OutlineUi.scroll`); one that hadn't loaded loads again. Requests from the UI wait
for `frame`, which has the server (`AppCx::cloud`). Screenshots: `08a`-`08g`, staged by `apps::outline::stage`.

Its field takes handwriting (`apps/outline/handwriting.rs`): with the ink layer's canvas empty on this page, the app
draws pen strokes inside the field straight into the panel with the fast waveform, and 0.9 s after the pen lifts
sends them to the server (`POST /handwriting`: MyScript or a model, see `docs/server.md`). The text read is added to
the field and the strokes it read are cleared by composing the UI back over them (`Drawing::compose`, one quality
refresh); strokes written meanwhile wait for the next reading. The placeholder steps aside at the first touch
(`OutlineUi.inking`). A finger on the field brings the keyboard, for corrections.

The Maps app (`src/apps/map/`, `ui/apps/map/`): story maps (`.map`, in the + menu; the launcher tile opens the most
recent one), drawn like an old atlas, black on white. The pen paints with the brush picked in the strip's flyout:
Land and Sea (the coast follows, ragged, with ripple lines out to sea, and the open sea beyond them stippled
so it never looks like land), Rough coast (frays the coast into inlets, spits and islets: `Map::weather`), Mountains, Hills, Forest, Desert, Swamp and Grass
(scattered over the land under the brush, each symbol filled white so the ones in front hide the ones behind),
Volcano, Lake, City, Castle, Town, House, Church, Tower, Ruins, Mill, Mine, Camp, Graveyard, Lighthouse, Bridge, Ship and
Compass (stamped where the pen touches), Clear (takes symbols away), and the Pen
(rivers, roads and names, on the shell's ink layer). The size cell cycles three sizes; for the scattered symbols it is also how thickly they fill (a few
trees with the small brush, thick forest with the large one: `DENSITY`). The eraser cell, and the
pen's eraser end, do the opposite of the brush: Sea for Land (and Land for Sea), smoothing for Rough coast, Clear for any symbol, erasing ink
for the Pen. A map has no edges: land is kept in 64-cell chunks wherever it is painted (`Map::bounds` finds it for
the file card). With the Move cell on a finger drags the map (`Surface::Scroll`, the shell's fast frames, a flash
when it lets go), and the zoom cell (showing the level) picks 25, 50, 100 or 200 % about the middle of the screen,
reloading the ink at that scale (`Drawing::load_scaled`, endless) and flashing the page. The format and the drawing
are nib-render's `map.rs` (version 3; versions 2 and 1 are read). Most symbols are sprites from Kenney's
Cartography Pack (CC0, `crates/nib-render/assets/kenney`, `sprite.rs`): each outline becomes black ink with a white
backing (what it encloses), drawn 1-bit at any size with the outline kept at least 2 map pixels wide; hills, round
trees, swamp and grass are still drawn as lines. `cargo test -p nib-render -- --ignored symbols_sheet` draws them all
at three zooms into `target/screenshots/map-symbols.png`. Add a kind at the end of `Kind::ALL`: the file numbers them.
The brush flyout lists the brushes in two columns. The map is drawn in
256 px tiles at the zoom, kept (up to 160) until something on them changes, so a drag draws only the tiles coming
into view; the tiles in view are copied into a canvas-sized buffer shown as 72 px bands. While the pen paints, each
loop turn draws what changed as a sketch (the coast and symbol outlines, no ripples or shading) into the frame Slint
drew and sends it out fast. On pen-up it dries: its tiles drawn again in full, its bands replaced, and Slint's
redraw of them sent as one flashing refresh of the area that changed (`AppCx::flash`), which clears the fast
frames' ghosts. On the strip, the pen is a finger.
Layers (the layer cell, showing the current one's number, and the notebook's flyout, shared as
`ui/apps/layers.slint`): each holds symbols and pen ink, the land under them all. They are the ink layer's layers;
the map follows each change for its symbols (`Map::layer_added` and the like) and draws a hidden layer's nowhere,
not in the web viewer or an export either. Showing or hiding one with symbols on redraws the map with a flash.
Synced maps are exported as PNGs from the web UI ("Exporting maps" in `docs/server.md`).
Screenshots: `24a`-`24e`.

The ink layer is shared: `Drawing::owner` names the app whose ink is loaded, and an app saves or keeps ink only
if it is its own (the notebook and the map each load theirs on open).

## Library (files on disk)

- The root is `NIB_DATA`, else `/home/root/nib/data` on the device. The simulator uses `<temp>/nib-data`.
- Folders are directories. Files are listed only if an app registers their extension (Apps, above), which says
  which app opens each type and in which mode (`edit` or `read`): `.ink` → Notebook (edit), `.pdf` / `.epub` →
  Notebook (read, i.e. reader mode, below). Settings > File types lists them.
  Other files are ignored. Code: `store.rs` (disk), `library_ui.rs` (lists and navigation), `previews.rs` (previews).
- An app may keep data on a file in its sidecar, `<file>.nib` (`store::sidecar`): not listed, and renamed, moved,
  trashed and restored with the file.
- `.ink` format v3, little-endian: `NIB\x03`, then `[u8 template, u8 layer count, u8 current layer, 0]`
  (template 0 blank, 1 ruled, 2 infinite). Then one flags byte per layer (bit 0 visible, bottom layer first), a `u32`
  stroke count, and for each stroke `[r, g, b, layer]` (bit 7 of `layer` marks a highlighter stroke), a `u32` point count and `(f32 x, f32 y, f32 radius)`
  per point. Points are panel pixels relative to the canvas's top-left, so changes to the chrome don't move ink
  (scrolling is undone before saving). Version 2 files (`NIB\x02`, `[template, 0, 0, 0]`, no layer table) load
  as one layer; version 1 files (`NIB\x01`, no template byte) load as Blank. Thumbnails show visible layers only. Files are written to a temporary file and then renamed into place.
- Saves happen once the pen is up and the ink has dried, and also when switching notebooks, leaving the
  notebook page, sleeping or quitting. Thumbnails and lists refresh when you leave the notebook page.
- Sidebar "Quick sheet" opens `<name>.ink` in the root folder. The file is only created once it has ink.

## File management

Everything is a tap; nothing is dragged or long-pressed (e-ink drags are slow and ghost). Disk side: `manage.rs`;
UI side: `library_ui.rs`, `manage.slint`, `files.slint`; state in the `Shell` global.

- ＋ (home and folder pages) opens a dropdown under the button: Folder (asks for a name), then what each app can
  make (`AppDef.new_kinds`; Notebook asks for a template and makes "Notebook N"). The pick goes to `Shell.make`,
  and from there to the app's `make`.
- Select (the circled tick in the files header) turns taps into picks: each card gets a box, ticked when picked
  (the pick shows nowhere else, so it's marked). The header says how many, with Select all and ✕. A thin bar on the
  bottom edge has Rename (one pick), Move and Delete. Leaving the page or opening another folder ends selecting.
- Rename and new folder use the name dialog: the on-screen keyboard, the text edited in Rust. Names are trimmed and
  may not be empty, contain `/` or `\`, start with a dot or pass 120 characters; a file keeps its extension.
- Move opens a folder picker: tap into folders (‹ goes up), then Move here. The items being moved aren't offered,
  and a folder can't go inside itself. A name already taken there is an error, shown in the picker.
- Delete moves to the Trash (sidebar > Trash): `.trash/<id>/` holds the item and `.origin` (where it came from).
  In the Trash a tap picks; the bar has Restore (back where it was, as "name 2" if the name is taken, recreating
  the folder if need be) and Delete forever; the header has Empty trash. Both of those ask first.
- A document's notes (`<doc>.nib`) are renamed, moved, trashed and restored with it.
- Sort (folder pages): Name or Last edited, folders first either way; the current one is ticked. Kept in `.settings`
  as `files.sort`.
- If the notebook or document that's loaded (or a folder it is in) is renamed or moved, the app follows it
  (`take_moves`, `App::follow_move`); if it's trashed, it is forgotten unsaved (it was saved when its page was left),
  so nothing writes to the old path.
- Errors (permissions, a vanished file) show on a line under the files header, with ✕ to dismiss.
- Blank and Ruled pages are A4 (height = width × √2), and scroll vertically, stopping at the bottom. Infinite pans in every direction,
  including up and left of where it started (negative coordinates; thumbnails shift that ink into view).

## Reader mode (PDF, EPUB, images)

- Images (PNG, JPEG, GIF, BMP, TIFF) are documents too: MuPDF opens a picture as one page, fitted and centred like
  a PDF's, and it can be annotated the same way (its notes in `<file>.nib`).
- A document opens in the notebook page with `reader` set (`src/apps/notebook/`: `reader.rs`, `book.rs`,
  `notes.rs`; UI in `ui/apps/notebook/`: `notebook.slint` and `reader.slint`). Pages flip; nothing scrolls.
- Reading: the strip is hidden and the pen does nothing. A tap on the left third goes back, the right third
  goes on, a sideways swipe turns too, and a tap in the middle opens the menu. Every 6th turn is a flashing
  full refresh to clear ghosting; the others are quality refreshes of the page.
- The menu is two bars one control high on the top and bottom edges. Top: Home and the title. Bottom: ‹, the
  page number (opens go to page), ›; then Aa (font size, reflowable books only), the pen and the sliders
  (display options). Each opens as a dropup above its button; a tap on the page closes the menu.
- The progress line: a 2 px black line along the bottom edge, as long as the page is through the document.
  On by default; the sliders dropup turns it off. Kept in the library's `.settings` (`key=value` lines,
  `reader.progress=0|1`; a dotfile, so it isn't listed).
- The pen in the menu starts annotating: it brings back the pen and the strip. In reader mode the strip's move
  cell is a tick that ends annotating (pages don't scroll), and the open strip has no Home cell (the menu has one).
- Rendering: MuPDF runs on its own thread (its context is per thread) and renders canvas-sized RGB images.
  PDF pages are fitted to the canvas and centred. EPUB is laid out at the panel's 229 dpi into canvas-sized
  pages with 1.2–1.5 cm margins, at a font size of 7–32 pt (12 by default). The pages either side are rendered
  ahead (a cache of 5). A font change lays the book out again and keeps the same fraction of the way through.
- Notes: `<document>.nib` next to the document (not listed in the library). Ink is stored per page in page
  points, so it stays put whatever the canvas size. Format, little-endian: `NIN\x01`, `[u8 layer count,
  u8 current layer, 0, 0]`, one flags byte per layer, `u32` last page, `f32` font size, `u32` stroke count,
  then per stroke `u32` page, `[r, g, b, layer]` (bit 7: highlighter), `u32` point count and `(f32 x, f32 y, f32 radius)` points.
  Ink is saved as for notebooks and before every page turn; the page and font size on leaving.
- An EPUB's page breaks move with the font size, so a book with notes asks before changing it (once per opening).
- Previews in the file browser (the notebook's `preview`, `book::thumbnail`, rendered by `previews.rs`; the drawing
  is nib-render's `preview.rs` and `document.rs`, which the server's web previews use too): an EPUB's cover image (nib-render's `epub.rs`
  reads the zip and the OPF: `properties="cover-image"`, else `<meta name="cover">`, else an image named cover),
  else its first page; a PDF's current page (from its notes). They render on a thread of their own, a batch at
  a time; the card shows the type's icon until its preview arrives, then the lists refill once. Kept in memory
  by path, modified time and page.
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
  use the scroll waveform (mode 2). When the finger lifts, one refresh settles the area: quality for lists, and a flashing
  full refresh after the notebook page scrolled or panned, which clears the ghosting.
  The pen only ever inks, and only inside the canvas.
- Wet ink: each pen sample draws only the stroke's newest segment (`Ink::paint_tail`), hard-edged, straight into
  the panel, so its cost doesn't grow with the ink on the page (where a higher layer's ink is in the way, the area
  is recomposed instead). It goes out with `MonoFast` (mode 0), but at most once per 20 ms (`INK_FRAME` in
  `event_loop.rs`, `NIB_INK_FRAME_MS` to tune): the pen reports a few hundred samples a second, and sent one
  swap each, every tiny overlapping update waited for the last on the glass and the ink fell further and further
  behind the tip. The first sample after a pause goes out at once.
- Dry ink: 750 ms after pen-up, strokes are redrawn anti-aliased in their colour (each stroke one coverage mask,
  blended once: a pixel-wide ramp at the edge) and their area gets a quality/colour refresh. Discs are spaced a
  third of the radius apart along the stroke, not one per pen sample (samples are ~0.5 px apart). Pen samples
  are already smooth (sub-pixel jitter), so positions are not filtered: that would only add lag.
- Strokes live in an ink layer composited over Slint's own buffer (`drawing.rs`), so UI repaints
  and the eraser never lose or corrupt ink.
- Default colour is black. Brushes: ballpoint, fineliner, marker, pencil, calligraphy, highlighter and Ask (below). Calligraphy is a
  chisel nib at 45°: its width follows the direction of travel (smoothed), not pressure.
- The highlighter is a translucent tint, not ink: each stroke is rasterised as one coverage mask and multiplies
  what is under it by its colour lightened to 50 % (`HIGHLIGHT_ALPHA` in nib-render's `ink.rs`), so text under it stays black and
  a stroke never darkens where it crosses itself (two strokes do). Wet, it is a black 1-in-4 stipple (a light tint
  would be white in the 1-bit fast refresh); it dries to the tint. Live ink only ever adds its newest segment
  (the stipple is on a fixed grid, so drawing it twice is harmless); anything that redraws existing ink
  recomposes the area from the UI shadow first, as the tint and anti-aliased edges are not idempotent.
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
- Ask (the last brush; `apps/notebook/ask.rs`, `script.rs`): write a question by hand, and 2 s after the last
  stroke a picture of the page (document page and ink, the question boxed in red) goes to the nib server, which asks a
  language model (`docs/server.md`, Ask). The reply streams back and is written under the question in a
  single-stroke font picked in Settings > Pen & ink (`script::Hand`: EMS Pepita handwriting by default, or Hershey
  Roman Duplex, Roman Simplex, Script or Italic; `hand-*.txt`, licences in `hand-LICENSE.txt`; saved as `ask.hand` in
  the library's `.settings`; the pane is `ui/apps/notebook/hand.slint`), about 40 strokes a second, wet and
  fast. Each stroke fades in: it appears as a sparse 1-bit dither that fills in over three 70 ms steps (all fast
  refreshes, `ink::FADE_LEVELS`, `drawing::FADE_STEP`), and the reply dries with one quality refresh like
  pen ink; on a Ruled page it sits on the lines. It has a slight white halo (`ink::HALO`, 3 px): dark ink and print
  around its strokes are cleared, light ruled lines and highlighter tints kept, so it reads over anything (stroke
  layer byte bit 6). It is ordinary ink: saved, erasable, selectable. Asking happens
  on the Ask layer, a layer kind of its own (one per notebook, layer flag bit 1): an Ask stroke picks it, and the
  first adds it on top (with all 8 layers used and none of them the Ask layer, asking stays on the current one). Writing pauses while the pen is down, and a new question waits for the reply. Problems (not signed
  in, no model set up) are written the same way, in grey. The brush is listed only when the server has a model:
  opening a file asks (`GET /ai/models`, `check_ask` in `run.rs`); signed out, no models or an older server hide it
  (and a pen on Ask goes back to the ballpoint), an unreachable server leaves it as it was. Each notebook or document is one conversation: its thread
  id is kept in the file (`.ink` version 4, notes version 2) and given out the first time something is asked.
  The reply being written is nib's one animation: it is content.
- Layers: up to 8 per notebook, bottom first. New ink, the eraser and select work on the current layer only,
  and hidden layers aren't drawn. The layer flyout lists them top first: the eye shows or hides a layer, and
  tapping the row picks it and closes the flyout. It opens from the collapsed strip too, which stays collapsed. The footer adds a layer (above the current one), moves the current one up or down,
  or deletes it with its ink; its last button shows or hides every layer (it shows the eye it will set: closed
  while all are shown). Inking on a hidden current layer shows it again. Layers are numbered from the bottom; the
  Ask layer has the Ask icon instead of a number, in the flyout and on the strip's layer cell.
- Brush size is a percent of the brush's own width: presets 60 / 100 / 180 %, and 5–5000 % in the dialog.
- Simulator: left mouse = touch, right mouse = pen, Shift + right = eraser.

## System services

- Quick actions and Settings: frontlight − / + (10 % steps) or tap the bar to set it. The level uses a
  square curve over raw 0..2047. The status bar shows battery % and charging state. The battery is re-read
  every 30 s, and the cable is checked every 2 s.
- Power key: short press = sleep/wake, hold 2 s = quit. The Sleep quick action does the same as a short press.
  Simulator: P = power key.
- Waking asks for the device passcode again, when one is set (`wake_lock.rs`, `LockUi`): the passcode page over
  everything, set under the sleep screen so nothing that was open shows first. `pincode-rs login` checks it on a
  thread (wrong ones count against the key store's tries, as at boot). While locked no pen reaches the apps and the
  quick-actions dropdown doesn't open; power still sleeps, and holding it quits to xochitl, the way out once the tries
  are used up (it asks for the PUK).
- Sleep: draw the sleep screen, full refresh, frontlight off, then logind `Suspend` once the e-paper
  power chip allows it (blocks until `PrepareForSleep(false)`), then restore the light and do a full refresh.
  The chip (`g2194-regulator`, i2c `1-0048`) keeps VPDD up for 30 s after every refresh and fails a suspend
  until then ("Can't suspend, vpdd timer running", -EAGAIN). logind still reports a wake-up, so nib checks
  `/sys/power/suspend_stats/success` to tell a refused suspend from a real one, waits for the chip's
  `vpdd_timeout_ms` to reach 0, and retries (below). Nothing is drawn while asleep, since that would
  restart the chip's timer. The power key wakes at any point. Going through logind
  runs reMarkable's systemd sleep hooks: the sleep wake sources are power key, cover, charger and RTC
  (not pen/touch); they also force charger mode and swallow the waking power press.
- Refused suspends are retried every 2 s, five times, then every minute for as long as it takes: never given up,
  since awake behind the sleep screen the battery runs down.
- Auto-sleep: with nothing touched (pen, finger or power key) for the time picked in Settings > Sleep & power
  (5, 10, 15, 30 or 60 minutes, or never; 15 until changed; `power.sleep-minutes` in the library's `.settings`,
  0 = never), nib falls asleep as if power had been pressed (`Sleep::idle_due`, `event_loop.rs`).
- Low battery (`sleep.rs`): on battery at 4% or less (`OFF_PERCENT`), nib turns the tablet off. Awake, the battery is
  checked every minute and two empty readings in a row turn it off. Asleep nothing runs, so each suspend sets a wake-up
  alarm (a timerfd on `CLOCK_BOOTTIME_ALARM`, which the kernel puts on the RTC, a sleep wake source): in 6 h, or 1 h
  at 15% or less. Woken by it (`SuspendOutcome::Alarm`), nib reads the battery (twice, 2 s apart, if it looks empty),
  then turns off or suspends again, drawing nothing and leaving the light off. Turning off saves every app, draws
  "The battery is empty" with a full refresh (it stays on the glass with the power off), waits 3 s for it to finish,
  then calls logind `PowerOff` and waits to be stopped. The simulator can't power off and quits instead.
- Wi-Fi (`nib-system` `NmWifi`, UI glue in `wifi_ui.rs`, state in the `Net` global): radio toggle, scan, networks in range
  (signal, lock, saved), join with a password typed on the on-screen keyboard (`keyboard.slint`), disconnect and forget.
  Saved connections are NetworkManager's, shared with xochitl. A new network that fails to join is deleted again, and
  the reason ("Wrong password") is shown with an "Enter password" button. State is polled every 2 s; the list only
  while Settings > Wi-Fi is open. Simulator: a fake whose secure networks all use the password `password`.
  Read-only check on the device: `cargo build -p nib-system --features networkmanager --example wifi-status`.
  Careful when deploying over Wi-Fi: switching the radio off or joining another network drops the SSH link.
- Sync & account (`cloud.rs`, UI glue in `cloud_ui.rs`, state in the `Account` global): signs the tablet in to a
  nib server (`docs/server.md`) with a code confirmed on a phone or computer. The pane shows the code, the address and a
  QR code of the address with the code in it, drawn at whole panel pixels per module. No countdown: the code just
  expires and the pane says so. The account (server, device token, name, email) is `data/.account`, `key=value` lines,
  mode 600. A setup command from the server's web UI can write it over USB, so nothing is typed on the tablet; nib
  reads it at startup and again when the pane opens while signed out. HTTP runs on its own thread ("nib-cloud", a
  current-thread tokio runtime) through `nib-client`, and the UI timer (500 ms) drains its outcomes, so the UI never
  waits on the network. TLS is rustls with the `ring` provider (aws-lc-rs needs cmake and more to cross-compile) and
  webpki-roots, so it doesn't depend on the device's CA store. A 401 signs the tablet out; an unreachable server keeps
  the account and says so. About shows the server and the email signed in to it.
- Apps and the server (`calls.rs`): `cx.cloud()` is the server as the signed-in tablet. `call(request, done)` runs
  `request` (an async closure given a `nib_client::Client` that sends the device token) on a network thread of its
  own ("nib-calls"), each call a tokio task so a long one doesn't hold up the others, and runs `done` with the result
  on the UI thread. `stream(request, part, done)` is the same for an answer in pieces: `request` hands each to
  `Parts::send`, `part` gets them in order. Results arrive from a 50 ms timer that runs only while calls do. Not
  signed in, `done` gets `Fail::SignedOut` (never from inside `call`); a refused token also signs the tablet out in
  Settings. `cancel(id)` drops a call and its callbacks. For requests the generated client has no method for (a
  streamed reply), `nib_client::ClientInfo` gives the `reqwest` client, with the token, and the base URL.
- Sync (`sync_ui.rs`, the `nib-sync` crate; the protocol is in `docs/server.md`, Sync): while signed in, the library
  is kept in step with the server, on a thread of its own ("nib-sync"), over the live connection (a WebSocket to
  `/api/live`, which says at once when another device changed something). Settings > Sync & account starts it with
  the account and shows where it is at on one line ("Up to date", "Syncing…" with no count, "Offline · last synced
  …"), written only when that changes. A refused token signs the tablet out. Files the shown app has open
  (`App::open_files`) are held: sync doesn't write them until the page is left, which pokes it, and so do file
  moves; saves are found by a scan every 20 s. What sync changed refills the lists (one refresh) and goes to the
  other apps (`App::changed_on_disk`: the notebook forgets a file it has loaded, so it is read again). A file deleted
  on another device goes to the Trash here. When a file was edited here and elsewhere, the edit here becomes
  `Name (Paper Pro copy).ink` (`nib simulator copy` in the simulator).
- See `docs/system-apis.md` for the full device survey (Wi-Fi, sensors, pen battery, …).

## Open items / unverified on hardware

- Pressure curve: real writing pressure sits around 0.03–0.35, so strokes stay thin.
- Notebooks have one page each.
  Previews aren't kept on disk, so they render again after a restart.
- Sync & account has only run in the simulator and the screenshots; sync itself only in the e2e tests (`nib-e2e`).
- Wi-Fi join, disconnect and forget have only run against the fake; state and the network list are checked on
  the device (2026-12-10).
- Updates (Settings > About): one installed on the tablet through a dev server (2026-12-14); the roll-back in
  `run-nib.sh` hasn't been needed yet.
- Starting at boot (nib in `/data`, its own passcode screen). Checked (2026-12-14): the boot order (nib before `/home`, xochitl skipped), the passcode screen, and
  handing over to xochitl and back. `pincode-rs login` and `change` were checked by hand with a known passcode (the PIN
  needs its newline; `change --old <old>` takes the new one on stdin), and answering homekey's request by hand released it. Unlocked by nib itself at boot (dummy passcode, 2026-12-14). Not yet: the passcode after waking.
- Power: the wake-up alarm and turning off are untested on the tablet: that the alarm really wakes it from
  suspend (and that reMarkable's sleep hooks don't mind), that `PowerOff` from nib leaves the battery-empty screen
  up, and how much an alarm wake costs.
- Sleep: the early wake-up (refused suspend) is diagnosed from the device journal (2026-12-10); the fix (wait for
  the chip, retry) has not run on the device yet. Check too that xochitl does not come back after resume.
- Panel orientation versus Slint's coordinate system; whether a `RenderingRotation` is needed.
- Scale factor 2.0 (≈229 dpi) and font availability through fontconfig (dlopen'd at runtime).
- The chroma threshold and mode choices (3 vs 4 vs 5) need on-device visual review.
- Coalescing many small dirty rects into fewer swaps.
