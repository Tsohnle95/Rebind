# F01 "Still" — window presentation evidence

**Reference:** `Aperture-Focus.html#11-0` from the owner's Codex
visualizations folder (2026-12-11). The hash selects study **F01 "Still"**
(`id 11`, page/scene `0`) from *Aperture & Focus — Round 02*.

**Scope:** the six screens the reference frame exposes are all implemented:

| # | Screen | Reference capture | Port capture |
|---|---|---|---|
| 0 | Mouse lighting | [reference-mouse-0.png](f01/reference-mouse-0.png) | [rebind-mouse-0.png](f01/rebind-mouse-0.png) |
| 1 | Sensitivity (DPI) | [reference-mouse-1.png](f01/reference-mouse-1.png) | [rebind-mouse-1.png](f01/rebind-mouse-1.png) |
| 2 | Mouse buttons | [reference-mouse-2.png](f01/reference-mouse-2.png) | [rebind-mouse-2.png](f01/rebind-mouse-2.png) |
| 3 | Key bindings | [reference-k95-0.png](f01/reference-k95-0.png) | [rebind-k95-0.png](f01/rebind-k95-0.png) |
| 4 | Keyboard lighting | [reference-k95-1.png](f01/reference-k95-1.png) | [rebind-k95-1.png](f01/rebind-k95-1.png) |
| 5 | Disconnected | [reference-none.png](f01/reference-none.png) | [rebind-none.png](f01/rebind-none.png) |

The measured side-by-side sheet is
[contact-sheet.png](f01/contact-sheet.png); page 0 and the key-bindings page are
shown at full size in [compare-mouse-0.png](f01/compare-mouse-0.png) and
[compare-k95-0.png](f01/compare-k95-0.png). A real window launch is captured in
[f01/live-window.png](f01/live-window.png).

## How the reference was measured

The reference is a self-contained HTML gallery. Its `.frame` is a fixed
`1200 × 760` grid with columns `200 / 544 / 456` and rows
`84 / 100 / 76 / 308 / 108 / 84`:

```
"b d p"  84
"s s h"  100
"s s t"   76
"s s e"  308
"s s f"  108
"n n a"   84
```

The gallery page was loaded in Chrome 158 headless at a 1200 × 760 viewport,
device scale 1, scrollbar hidden, with the gallery header/intro removed so the
frame sits at 1:1. Computed geometry, font sizes, colours, borders, gaps and
padding were dumped from the live DOM (`getBoundingClientRect` +
`getComputedStyle`) before drawing each screen. Those measurements, not the
screenshots alone, drive the Slint coordinates. The key numbers:

- Stage `0,84 → 744,676`; art `345 × 456` at `199.5,152` (the reference is
  `345.45` wide at `199.27`; the port uses the pre-scaled 345 px artwork).
- Right column content `x = 784`, width `376` (the `456` cell minus the
  reference's `40px` inline margin).
- Title `44px / 480`, Helvetica-tuned tracking `-2.75 … -3.6px` by string, at
  `y = 106.7`; target row `184–260`; editor `281.5–546.5`; saved-colour row
  `568–676`; rail `676–760`.
- Mouse masks `#f0eeff` (logo) and `#b6a5ff` (wheel), saved
  `#ff6256 #ffac51 #f9db69 #79e8ab #49c8f9 #657bff`; keyboard `#65cfff`.
- Dialogs: `420` wide, 14 px radius, `#101214`, `26px` padding, 1 px
  `#ffffff14` border, centred; profile card 346 px tall with two rows, device
  card 196 px, permissions/flash 190 px, macro 200 px, capture 113 px.
- Toast: `#252629`, radius 10, 48 px tall, bottom 30 px, centred.

## How the port is captured

The shipping window is `crates/configurator/ui/app.slint`: a fixed
`1200 × 760` Slint window. Two ignored, hardware-free tests render it through
`MinimalSoftwareWindow` at 1× into `target/ui-render-still/`:

```sh
cargo test -p configurator --locked render_still_pages -- --ignored --test-threads=1
cargo test -p configurator --locked render_still_overlays -- --ignored --test-threads=1
```

They fill the same demo state as the study (Daily/Studio, `#F0EEFF`,
`#B6A5FF`, 900/1700/2500 DPI — two hardware slots plus one host-cycled preset — G1 =
`⌘ + Shift + 4`, six saved colours), then
paint each page and the dialogs/applied/stop/toast states. No HID device, window
server, permission or `AppState` is used.

The other-input-devices and host-key dialogs are new in this build and have no
Chrome reference. `still-modal-other-devices` and `still-modal-other-keys` are
captured for layout review only and are deliberately **not** part of the delta
table below; the dialog geometry follows the profile card (420 wide, 26 px
padding) rather than a measured reference.

## Measured deltas

Per-pixel maximum-channel absolute difference against the Chrome reference at
1200 × 760, 1×. `mean Δ` is the mean over all pixels (0–255); `>30` is the
percentage of pixels whose largest channel differs by more than 30 levels.

| Screen | mean Δ | >30 |
|---|---:|---:|
| Mouse lighting | 1.382 | 0.826% |
| Sensitivity | 1.910 | 1.204% |
| Mouse buttons | 1.620 | 1.021% |
| Key bindings | 2.207 | 1.180% |
| Keyboard lighting | 1.548 | 0.731% |
| Disconnected | 3.185 | 0.663% |
| State · Profiles dialog | 2.919 | 1.193% |
| State · Devices dialog | 2.420 | 0.677% |
| State · Text macro | 2.787 | 1.080% |
| State · G-key output | 3.395 | 1.637% |
| State · Save to flash | 3.228 | 1.345% |
| State · Applied (save visible) | 1.492 | 0.902% |
| State · Stop lighting | 1.682 | 0.828% |

Heat maps: [diff-mouse-0.png](f01/diff-mouse-0.png),
[diff-k95-0.png](f01/diff-k95-0.png).

### Why the residual delta remains

The layout, colours, radii, borders, control sizes and art placement are
measured and match to ~1 px. The remaining difference is **glyph
rasterisation**: Chrome resolves `-apple-system` to SF Pro, while Slint 1.19's
font database on this macOS build cannot resolve the SF family (the hidden
system face is not a file). The port uses **Helvetica Neue**, the closest
installed face, and its advance widths were matched by tuning the reference's
letter-spacing (for example the title's `-1.9px` becomes `-2.75px` for this
face). That is why titles such as "Key bindings" and the "800" digits show a
small glyph-shape delta but the same box, baseline and line length. This is a
font-face limit, not an unmeasured layout: the reference values were extracted
from computed styles and the box geometry is checked by the `still_*` tests.

## Flows implemented

All controls are wired to the real `AppState`/worker rather than the study's
simulated data:

- **Device picker** lists the real `devices` model and selects through
  `select(index)`. Only the visible device control (name + icon + chevron) is
  clickable; the rest of the header cell is inert, so focusing the window cannot
  open it accidentally. The profile control uses the same content-sized hit
  area.
- **Profiles** dialog: load (`load-profile-named`), delete
  (`delete-profile-named`), create (`save-new-profile`), update current
  (`save-profile`), duplicate/empty errors inline, and a scrollable list.
- **Mouse lighting**: Logo/Wheel target segments, lighting switch
  (`set-sensei-lighting-enabled`), inline hue/white/black field
  (`pick-color-field` -> RGB props -> `edit-changed`/autosave), editable hex
  (`commit-hex`), RGB sliders, saved swatches (pick/forget/add through the real
  palette callbacks), Apply, Undo, and the flash-gated Save to mouse.
- **Sensitivity**: two–four presets, preset add/remove, numeric field and
  slider (100–12,000 step 100), per-preset bars, Apply/Undo.
- **Mouse buttons**: seven callouts and a matching list, part select, Set
  binding (native key capture), Clear, Defaults, View all 7.
- **Key bindings**: all 110 key hit boxes, G1–G6 row, full key list, binding
  readout, Set binding (native capture; modifier chords become G-key `Chord`
  actions, while host remaps stay single-key and say so), Clear, Text macro,
  G-key output (start/stop + accessibility/Input Monitoring links), Bindings
  list, and "Local to this Mac".
- **Keyboard lighting**: All-keys target, inline field/hex/RGB, saved swatches,
  Apply lighting, Stop lighting, Undo.
- **Disconnected**: Scan for devices (`refresh`).
- **Transient state**: bottom-centre confirmation toast (2.4 s timer) for
  explicit profile actions and the physical keyboard's profile cycle.
  Background `status` updates — including the periodic inventory line — are
  deliberately not mirrored, so nothing pops up on a timer.
- **Escape** closes the open surface; text fields accept Enter and commit on
  blur; the native key-capture monitor retains Esc-to-cancel.

The colour-field ramp was checked independently against the reference canvas:
`the_colour_field_samples_the_reference_ramp` samples the reference screenshot
at six normalised positions and asserts the Rust conversion is within 5/255.

## Host-managed DPI cycle

The reference/prototype shows three preset segments and Add/Remove up to four.
The Sensei 310 wire protocol has only **two hardware slots**: `0x53` carries
preset 1 or 2, and the `0x92` readback returns two values. The mouse's CPI
button toggles those two slots.

Rebind makes presets 3/4 real by reading the active slot every 120 ms and
rewriting the *inactive* slot with the next logical preset after each physical
press. The button therefore walks 900 -> 1700 -> 2500 while the app runs; the
two hardware slots still hold only two values at any instant. Regression tests:
`host_cycle_sequence_is_900_1700_2500`,
`host_cycle_loads_the_next_preset_into_the_inactive_slot` and
`the_cycle_command_publishes_a_snapshot_and_releases_pending`.

## Deliberate copy differences

The study is a simulation. Three strings would be false in a shipping write
path, so the port names the real action:

- Flash confirmation: "On the device, this writes applied settings
  permanently. They cannot be read back or undone." (reference: "would
  permanently write"). The primary button is **Save to flash**, not "Simulate
  save".
- Profile dialog: "Profiles store lighting and DPI per device." (reference:
  "in this demo").
- The permissions card uses the real permission state and adds two small
  header links ("Accessibility", "Input Monitoring"); the one-sentence
  explanation and 190 px geometry are unchanged.
- The mappings dialog is titled "Bindings" (the reference's `list` popup title)
  and lists the real six G-key actions rather than the demo's host map.

## Verified / not verified

Verified in this port:

- `cargo test -p configurator --locked` (287 passed, 3 ignored).
- `cargo test --workspace --locked` (all workspace tests).
- `cargo clippy --workspace --all-targets --locked -- -D warnings`.
- `cargo fmt --all --check`.
- `cargo run -p configurator -- --self-check` opened a real 1200 × 760-content
  window, enumerated two attached devices, applied the inventory and joined the
  worker (exit 0).
- `./scripts/verify.sh` completed: fmt, clippy `-D warnings`, the workspace
  tests, the release build, the ad-hoc signed `dist/Rebind.app`, and bundle
  signature verification (`verify: ok`).
- The live window capture [f01/live-window.png](f01/live-window.png) is from
  the signed `dist/Rebind.app` release bundle: the same chrome and 1200 × 760
  content area (the extra 32 px is the macOS title bar in `screencapture`).
  This capture also caught and fixed the one label that the reference's exact
  nav width would have elided with Helvetica Neue ("Buttons" is given an
  invisible 2 px of extra hit width).

Not verified here (unchanged by a presentation port): a physical LED change
from this UI, a real USB write accepted by a device, and the macOS TCC grants
themselves. The hardware rows remain in
[acceptance-matrix.md](acceptance-matrix.md); this document does not promote
any of them.
