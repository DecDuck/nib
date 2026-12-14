# AGENTS.md

Guidance for agents working on nib, an app-of-apps shell for the reMarkable Paper Pro (colour e-ink).
Build, deploy and the device survey are covered in `docs/tablet.md` and `docs/system-apis.md`; the cloud server
(users, tablet sign-in) and its web UI (`web/`) in `docs/server.md`. This file is about
**designing for e-ink**. Read it before touching `crates/nib-tablet/ui/*.slint`.

Drawing nib's files (ink, the `.ink` and notes formats, document pages, previews) is `crates/nib-render`, shared
with the server, which draws the web UI's previews with it: keep Slint and the screen out of it.

Apps (the notebook, and any new one) are modules: `src/apps/<id>/` and `ui/apps/<id>/`, registered in
`src/apps/mod.rs`. See "Apps" in `docs/tablet.md` before adding one. The shell's Rust code never names an app; `app.slint` only places its page.

## Why e-ink is different

- **Every pixel change costs a refresh.** A quality or colour refresh takes hundreds of milliseconds and
  visibly flashes; only the 1-bit fast waveform feels instant, and it shows colour muted. A change that
  is free on an LCD (a highlight appearing, then disappearing) is two flashes here.
- **Nothing hovers.** The input is a finger or a pen. There is no pointer between taps.
- **Ghosting builds up.** Each partial refresh leaves a faint trace. Fewer, larger, deliberate changes
  beat many small ones.
- **Grey costs more than black.** Greys and colours are dithered and need slower waveforms. Black on
  white is the cheapest and crispest thing the panel can draw.

## Rules

1. **No hover, press or focus feedback.** Widgets must not change while a finger is down. The event
   loop enforces this: a tap reaches Slint as press, release and exit together on finger-up, so a
   pressed frame is never rendered (`event_loop.rs`, `Ctx::touch`). Don't work around it, and don't
   style `TouchArea.pressed` or `has-hover`.
2. **Don't show a state the screen already shows somewhere else.** A highlight is only worth its
   refresh when it tells the user something they can't already see. Examples:
   - The settings category list has no selected row: the right-hand pane's title names the category.
   - The status-bar cluster doesn't invert while the quick-actions dropdown is open: the open
     dropdown is the state.
   - The menu button doesn't invert while the sidebar is open; the sidebar doesn't mark the current page.
   - The Wi-Fi tile isn't filled when on: its icon (and the Wi-Fi line under the tiles) already say it.
   - The grid/list control is one button showing the *other* mode, not a two-state segmented control.
   - The notebook's layer, brush, size and colour flyouts don't mark the current choice: the strip cell
     they are joined to already shows it (the layer cell shows the current layer's number, the brush cell
     the select icon and its mode while selecting).
   - The reader shows no chrome while reading but the optional progress line; a tap in the middle of the page
     brings the menu's two thin bars. Its pen starts annotating, and the strip appearing shows it; the reader's
     dropups (go to page, font size, options) don't mark the button they hang from.
   - The map's brush and zoom flyouts don't mark the current choice: the strip's brush and zoom cells show it.
   - **Do** mark a choice that isn't visible anywhere else, e.g. the notebook's eraser and move cells
     are inverted while they are on, picked files get a ticked box, and the sort menu ticks the current order.
3. **No animations.** No `animate`, no transitions, no kinetic flourishes. Content jumps to its new state.
   The one exception is content: the Ask brush's reply is written stroke by stroke, like handwriting, each stroke
   fading in through 1-bit dither stages, all with the fast waveform, and dries with one quality refresh
   (`apps/notebook/ask.rs`). Don't fade with greys: they need the slow waveforms.
4. **Monochrome chrome.** UI is black on white with greys only for secondary text and hairlines.
   Colour is for content (ink, the brand mark), never for chrome state.
5. **Softly rounded, flat.** Corners are rounded but never pills: `Theme.radius-large` (16 px) for
   floating panels, `Theme.radius` (12 px) for buttons, tiles, fields and thumbnails, `Theme.radius-small`
   (8 px) for keys, check boxes and badges. Floating panels are `Card` (`widgets.slint`): white with a 2 px
   ink outline, and no shadow, blur or scrim: each would be dithered grey, and dimming the page behind an
   overlay repaints the whole screen. Where a panel joins another (a notebook flyout on its strip cell), square
   only the corners that meet. The one round shape is the passcode pad's keys (`PinPad` in
   `ui/passcode.slint`): that is what a passcode pad looks like. A dialog's main action is a filled
   `TextButton` (`primary`): that is a role, fixed for the dialog, not a state that changes.
6. **Spacious.** Lots of whitespace: pages have wide margins (`Theme.pad`, 28 px) and a gap between groups
   (`Theme.section`, 36 px), things within a group sit `Theme.gap` (16 px) apart, rows are 60 px (76 px with a
   detail line, `Theme.row`, `Theme.row-detail`) and controls 52 px (`Theme.control`). Separate with space
   before rules: hairlines (`Theme.line`) only between list rows, no heavy ink rules across a page. Never go
   below 44 logical px for a touch target, and prefer one clear action per row over dense toolbars. The
   exception is chrome drawn over an app's page (the notebook's strip and flyouts, the reader's bars and
   dropups): it uses `Compact` (44 px controls, 16 px padding) so it covers as little of the page as it can,
   rounded like the rest.
7. **Scrolling is the only drag, rendered fast.** Nothing else is dragged or long-pressed: moving files is
   select, then pick a folder (`manage.slint`). While a finger drags, every update goes out with the fast
   scroll waveform (`Refresh::Scroll`); one refresh "settles" the area when the drag ends: a quality one for lists, a flashing full
   one when the notebook page moved (it is all ink and lines, so fast frames ghost badly). Don't add scroll indicators that
   appear and fade. On the notebook canvas a finger is a resting palm unless the strip's move tool is on:
   writing must never scroll the page.
8. **Apps are full screen.** Shell pages (home, files, settings) have the status bar. Apps (notebook,
   reader, ...) take the whole panel and reach the shell through the swipe-down quick-actions
   dropdown, which has a Home button. Don't add a persistent app header.
9. **Ink is sacred.** Pen input goes straight to the ink layer with the fast waveform and never waits for
   the UI. Any chrome drawn over the canvas (the notebook tool strip and its flyout) must be excluded from
   inking (`ink-hole-*` and `flyout-hole-*` properties), so strokes never paint over controls. A flyout
   whose size follows data (the layer list) must get that data before the holes are read for the frame.
   Pen overlays (the eraser's trail, the lasso, the selection frame) are drawn fast while the pen moves
   and cleaned up by the one quality refresh on pen-up; a modal over the canvas (the size dialog) turns
   `canvas-live` off.

## Practical notes

- Layout is in logical pixels at scale factor 2 (810x1080 logical on the 1620x2160 panel).
- Render every state with `cargo test -p nib-tablet -- --ignored screenshots` and look at
  `target/screenshots/*.png` before calling a UI change done.
- Text input is the on-screen `Keyboard` (`ui/keyboard.slint`) with the shared `TextField` (`ui/widgets.slint`);
  use both for any new text input. Text is edited in Rust (see `Net.key`), because Slint strings have no substring. Shift isn't marked: the letters turning upper case already show it.
- Digits only are the shared `NumberPad` (`ui/widgets.slint`); a passcode is `PinPad` (`ui/passcode.slint`), round keys with backspace on the right. Passcode digits
  never reach Slint: it gets a dot per digit (`ui/passcode.slint`). The dots are pure black on white and
  their place is published (`fast-*`), so a change inside it goes out with the fast waveform
  (`refresh::fast_inside`): a dot fills as the finger lifts.
- Design tokens live in `ui/theme.slint` (`Theme`, and `Compact` for chrome over an app's page). Use them
  instead of literal colours and sizes.
- The font is Inter, embedded from `ui/fonts/` (Regular 400, Bold 700, ExtraBold 800). Stick to those
  weights, or add the matching TTF next to them.
- Never commit `libqsgepaper.so` or other files pulled from the device.
