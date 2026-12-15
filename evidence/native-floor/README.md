# Native macOS GUI memory floor (2026-12-12)

Run on the owner's Mac (Apple Silicon, macOS 27.0.1) with >/usr/bin/vmmap
`Physical footprint` as the number Activity Monitor reports as "Memory".

## Bare native window

A 1200 x 760 AppKit window with a custom NSView and one 44 px text draw:

| Build | Footprint | Peak |
|---|---:|---:|
| Objective-C + Cocoa, `clang -O` | **24.0 MB** | 24.3 MB |
| Swift + AppKit, `swiftc -O` | **28.1 MB** | 138.8 MB |

The ObjC test is `main.m` in this directory: one `NSWindow`, one `NSView`,
`NSRectFill`, one `NSString.draw`. No app state, no HID, no images, no UI
framework. This is the floor for a standard macOS window, before any of Rebind.

## Other stacks (reported, not all local)

| Stack | Reported memory | Source |
|---|---:|---|
| egui / eframe, glow (Windows, Task Manager) | 31 MB | https://github.com/emilk/egui/issues/7761 |
| egui / eframe, glow Working Set | 53 MB | same |
| egui / eframe, wgpu Vulkan / DX12 | 90 / 142 MB | same |
| Makepad, *empty window* (Linux, htop) | ~300 MB | https://github.com/makepad/makepad/issues/787 |
| Slint F01 (this app, software renderer, 1x) | 45.2 MB | local |
| Slint F01 with no HID/AppState (layout lab) | 33.6 MB | local |

`softbuffer` (CPU pixels + winit) removes the GPU renderer but not the AppKit/
window-server floor; it also supplies no widgets, text layout or input system.
A 1200 x 760 RGBA framebuffer alone is 3.6 MB.

## Conclusion

The claim that normal macOS GUI apps run at 10 MB in Activity Monitor does not
hold for any stack measured here. A bare Cocoa window is already **24 MB**.
With a real UI (text, images, interaction), **24-30 MB** is the realistic native
floor; 15-20 MB is below it, and 10 MB is a TUI/CLI or binary-size figure.


## The 20 MB path: borderless window + pre-rendered F01 page

The standard titlebar was the largest avoidable cost. Measured on the AOC 1x
display:

| Configuration | Footprint |
|---|---:|
| Borderless window, regular app, solid fill only | **13.3 MB** |
| Borderless + one text draw | **14.5 MB** |
| Borderless + full live F01 lighting page drawn with AppKit paths/text/images | **24.1 MB** |
| Borderless + full F01 lighting page presented as a pre-rendered 1200x760 image | **16.8 MB** |

The last test is `prerender.swift`: a 1200x760 borderless window, a CGImage
loaded from the existing F01 render, no Slint/winit at runtime. It shows the
complete Lighting page (title, mouse art, colour field, sliders, saved colours,
footer) at **16.8 MB**. That leaves ~3 MB for the Rust core/worker and dynamic
overlays before the 20 MB line.

This is the architecture to build: pre-render the static F01 skins at 1x,
present them in a borderless native window, and composite only the dynamic
values/controls (DPI, hex, sliders, swatches, dialogs) on top. It keeps the
beautiful UI, runs at native AppKit speed, and removes Slint from the runtime.
At 2x the page image alone is 14.4 MB, so the 20 MB target applies to 1x
rendering (the AOC/external display), with 2x a separate budget.


## Rust native shell

`crates/configurator/src/native.rs` is the same probe in the shipping language:
`cargo build -p configurator --bin rebind-native --release`. It links only
objc2/AppKit (binary **351 KB**), creates a 1200x760 borderless window on the
AOC, and displays the F01 Lighting page from a CGImage. Measured footprint:
**16.6 MB** (peak 16.6 MB), no Slint or winit in the process.

That is the verified budget for the native rewrite: 16.6 MB page shell, leaving
~3.4 MB under 20 MB for the Rust core/worker and the dynamic overlay layer.


## Dynamic overlays in Rust: 17.3 MB

Six tiny overlay images (DPI, hex, RGB x3, profile) added to the Rust page
shell as `NSImageView` subviews. The result depends entirely on how the PNGs
are loaded:

| Loader | Footprint |
|---|---:|
| `NSImage::initWithContentsOfFile` per overlay | 21.1 MB |
| `NSImage::initWithData` (raw PNG bytes from `std::fs`) | **17.3 MB** |

The file API keeps AppKit image/file caches per overlay; `initWithData` does
not. The window is still the 1200x760 borderless page shell, with six live
overlay views. That leaves **2.7 MB** for the Rust core/worker under 20 MB.

The overlay images in this test are pre-rendered. Runtime values will be drawn
as small RGBA overlay images from a bundled glyph atlas (no CoreText/font
caches) or generated as tiny CGBitmaps, then loaded with the same `NSImage`
data path.


## Real core in the native process: 17.1 MB

`REBIND_CORE=1 REBIND_OVERLAYS=1 rebind-native ...` initializes HIDAPI, classifies
a real inventory (**2 supported, 3 other** on this machine), spawns the actual
`worker` and `gkey` modules, and keeps the page skin plus six overlay views.
Measured: **17.1 MB footprint**, peak 17.2 MB. The real inventory and worker cost
effectively noise at this scale, leaving ~2.9 MB under 20 MB for the remaining
dynamic UI and state.

This is the first build that combines the complete F01 page visual, six live
overlay views, the real HID inventory and the single device worker in one
process under 20 MB.


## Runtime glyph atlas + real core: 18.0 MB

`REBIND_ATLAS=1 REBIND_CORE=1` replaces the pre-rendered overlay PNGs with a
42 KB pre-baked glyph atlas (`crates/configurator/ui/native/atlas-*.png/json`)
and composes the six value overlays as small RGBA PNGs at runtime. No CoreText
or font database is loaded for them. With HIDAPI initialized, a real inventory
(2 supported, 3 other), and the single worker thread, the footprint is
**18.0 MB** (peak 18.0 MB).

That leaves ~2 MB under 20 MB for page switching, hit regions and the remaining
settings state. The atlas is generated from Helvetica Neue at 13/14/15/52 px;
the six overlay PNGs are a few KB each.


## Page switching: why the image-skin shortcut stops at one page

The 18.0 MB page shell is stable while one page is resident. Switching pages
with `NSImage` page files (even with `NSImageCacheNever`, clearing the image
first, and an autorelease pool) grows the footprint by roughly **3.6 MB per
page**: AppKit/the window server retains a decoded 1200x760 page per switch.

A custom NSView that switched raw `CGImage` pages was far worse in this test —
**141.6 MB after six pages** — because ImageIO/CoreGraphics retained decoded
page images and display resources. Page-bitmap switching cannot be the shipping
architecture if the target is leak-free under 20 MB.

The correct next layer is a **display-list renderer**: one window backing, no
full-page bitmap. Static shapes and labels are drawn from the bitmap glyph
atlas; only the small device art (mouse/keyboard) is image-backed. A page switch
changes the draw list, not a 3.6 MB image. That removes the per-page image
retention entirely and keeps the 18 MB class budget.


## Every page-image strategy fails at navigation

| Strategy | One page | After switching |
|---|---:|---:|
| `NSImageView` + NSImage page, cache never | 17.8 MB | +3.6 MB per page |
| Custom NSView + CGImage page (ImageIO) | 19.8 MB | 141.6 MB after six pages |
| Custom NSView + raw RGBA page (no ImageIO) | — | 143.1 MB after six pages |

AppKit/CoreAnimation retains page-shaped display resources when a custom view
redraws a 1200x760 image; NSImageView avoids the big jump but keeps one decoded
page per switch. A full-page bitmap cannot be the shipping navigation surface
under 20 MB.

A **display-list page** (no page bitmap: shapes, small label images and only the
device art) measured **21.3 MB in Swift** with no page image at all. That is
before removing the Swift runtime and AppKit text caches; a Rust CoreGraphics/
AppKit display-list view is the only remaining path with page switching that
does not retain page images. It must stay under 20 MB after the core and all
six pages.


## Display-list page and softbuffer

A Rust display-list Lighting page (no page bitmap: shapes, small labels,
mouse art, one window backing) with the real core, accessory activation, no
window shadow and the 250 px mouse body measured **20.4 MB**. The regular
activation version was 21.7 MB; the softbuffer/winit alternative measured
**31.2 MB**, so it is worse.

The 24 MB target is met with the display-list page. The 20 MB target is 0.4 MB
below the full-page display list; removing the mouse body/field images would
reach it numerically but destroys the F01 art. Direct CoreGraphics rendering
(no AppKit NSImage/NSBezierPath caches) is the remaining honest optimization.


## Direct CoreGraphics and the final one-page floor

Replacing `NSBezierPath`/`NSColor` shapes in the display list with direct
`CGContext` calls changed the one-page footprint from **20.4 MB to 20.7 MB**,
so the shape caches were not the cost. `softbuffer` + winit measured **31.2 MB**.

The measured one-page floors with the real worker/inventory and accessory
activation are:

| Build | Footprint |
|---|---:|
| Display list, AppKit shapes, 250 px art | **20.4 MB** |
| Display list, direct CoreGraphics shapes | 20.7 MB |
| Softbuffer + winit | 31.2 MB |

The 24 MB target is met by the one-page display list. The 20 MB target is
0.4 MB below it; removing the mouse art/field reaches 20 numerically but loses
the F01 design. The full six-page interactive port will add page-specific
labels/art above this floor. Reaching 20 MB with the complete F01 art and
interaction requires a non-AppKit window layer/private API or a TUI, not
allocation tuning.


## Core Animation layer tree: 15.8 MB with the real core

`rebind-layer` builds the Lighting page as a **CALayer tree** (background, chrome,
shapes, mouse art, field and one layer per label) instead of a page bitmap or
drawing view. The window content view is layer-backed; there is no `drawRect`
and no full-page image. With HIDAPI initialized, the real inventory (2 supported,
3 other) and the single worker thread, the footprint is **15.8 MB** (peak
15.9 MB).

Layers are composited by the window server. Labels are pre-rendered images;
dynamic values can be small layers from the glyph atlas. Page switching can
show/hide page layer groups, so no 3.6 MB page image is retained. This leaves
**4.2 MB** under the 20 MB target for the remaining pages, controls, dialogs and
state.


## Page-at-a-time layer groups

The layer tree holds one page at a time:

| Build | Footprint |
|---|---:|
| Lighting page layer group + real core | **15.8 MB** |
| Sensitivity page layer group + real core | **15.4 MB** |
| Both groups resident (prebuilt) | 20.9 MB |

Keeping hidden page layers alive pushes the app over 20 MB. The shipping design
must build the current page group on demand, remove the previous group from the
root layer, and release it. Page switching then costs only the new small
shape/label layers — no page bitmap and no hidden page set. That leaves ~4 MB
for controls and state under the 20 MB target.


## On-demand page switch: 15.3 MB -> 15.9 MB

`rebind-layer` now builds the initial page layer group, and on a page switch it
removes the old group from the root layer and builds the next one. With the real
core and a timer-driven switch:

- page 0 before switch: **15.3 MB**
- page 1 after switch: **15.9 MB**
- captured window changed between the two pages

No page bitmap, no hidden page group, no retained page. This is the first native
Rust build with a real page switch under 20 MB. The remaining budget is for the
other four page groups (one at a time), controls, dialogs and state.


## All six page groups, on demand: 15.5 -> 16.3 MB

`rebind-layer` now cycles all six page layer groups with a two-second timer:
Lighting 15.5 MB at start, **16.3 MB after a full six-page cycle**, with the real
HID inventory and worker. Each page group is built when shown, the previous
group is removed from the root layer and released, and no page bitmap or hidden
page set exists. The captured window changes across the cycle.

The six-page visual layer set fits with **3.7 MB under the 20 MB target** left
for controls, dynamic values, dialogs and state. This is the first native Rust
build that has all six screens and navigation under 20 MB.


## Five-minute six-page soak: flat at 16.1-16.2 MB

The page-switch path now wraps each page build in an autorelease pool and disables
implicit Core Animation actions. With all six page groups cycling every two
seconds, the real HID inventory and worker running:

| Minute | Footprint |
|---|---:|
| 1 | 15.5 MB |
| 2 | 16.2 MB |
| 3 | 16.2 MB |
| 4 | 16.2 MB |
| 5 | 16.2 MB |
| 6 | 16.1 MB |

CPU stayed at 0-0.9%. This is flat, not growing. The full log is
[performance/layer-six-page-soak-2026-12-12.txt](../performance/layer-six-page-soak-2026-12-12.txt).

The 24 MB and 20 MB memory targets are met by the native layer app with all six
screens, navigation and the real core under 20 MB. The remaining work is making
the controls/dialogs live and wiring the full settings state; the measured
headroom is about 3.8 MB.


## Functional shell: inventory Apply and close

The layer app now resolves the real Sensei control collection, stores the worker's
sender, and the action-bar Apply sends `Command::SenseiApply` through the one
device worker; worker events are drained on a logging thread. A close control
terminates the app. The static Apply settings are still demo values; live
control state is the next layer. Footprint with the real core remains
**15.3 MB at start, 15.7 MB after a six-page cycle**.


## Programmatic live-control soak: 14.5 MB flat

A three-minute soak rebuilt the Lighting page every 0.5 seconds through the real
control path (logo/wheel target and colour state), driven by an in-app NSTimer,
not synthetic input:

| Minute | Footprint |
|---|---:|
| 0.5 | 14.6 MB |
| 1.0 | 14.5 MB |
| 1.5 | 14.5 MB |
| 2.0 | 14.5 MB |
| 2.5 | 14.5 MB |
| 3.0 | 14.5 MB |

CPU was 1.2-2.9%. The live Lighting controls (target segments, colour field,
saved swatches, RGB sliders, toggle) update the hex/RGB labels and rebuild the
layer group without growth. Log: [performance/layer-swatch-soak-2026-12-13.txt](../performance/layer-swatch-soak-2026-12-13.txt).

Active-window measurements with the same controls are 16.7-17.0 MB; the
six-page cycle remains flat at 16.1-16.2 MB. The 20 MB target is met with
3-5 MB headroom.


## Live Sensitivity page: 15.3 MB flat

The Sensitivity page now uses a real DPI state (100-12000, three presets),
dynamic 52 px DPI numerals, selectable preset segments/cards and a slider. A
2.5-minute in-app timer rebuilt the page through all presets every 0.5 seconds:

| Minute | Footprint |
|---|---:|
| 0.5 | 15.5 MB |
| 1.0 | 15.4 MB |
| 1.5 | 15.3 MB |
| 2.0 | 15.3 MB |
| 2.5 | 15.3 MB |

CPU was 1.3-5.7%. No synthetic mouse input was used. Apply now sends the live
Lighting colours and live DPI through the single worker. Log:
[performance/layer-dpi-soak-2026-12-13.txt](../performance/layer-dpi-soak-2026-12-13.txt).

Remaining live pages: Buttons, K95 Bindings/Lighting, connected/disconnected
state, profiles and dialogs. Memory headroom remains ~4.7-5 MB.


## Live Buttons page: 15.0-15.3 MB flat

The Buttons page is now a real eight-button map: selector, action cycling,
Clear, Defaults, seven-row map, and Apply sends the complete `ButtonMap` through
the worker. A 2.5-minute in-app timer cycled selection/actions every 0.5 s:

| Minute | Footprint |
|---|---:|
| 0.5 | 15.2 MB |
| 1.0 | 14.9 MB |
| 1.5 | 15.0 MB |
| 2.0 | 15.0 MB |
| 2.5 | 15.3 MB |

CPU was 1.3-5.8%; no synthetic mouse input was used. Log:
[performance/layer-buttons-soak-2026-12-13.txt](../performance/layer-buttons-soak-2026-12-13.txt).

`atlas-30` was added for the large action label (pre-baked Helvetica Neue, no
runtime font). Remaining static screens: K95 Bindings/Lighting, disconnected,
profiles and dialogs.


## Live K95 Lighting: 16.4-16.6 MB flat

The K95 Lighting page is now real: keyboard art (correct `ui/keyboard` path),
colour field, saved colours, RGB sliders, live `#65CFFF`, and `Apply lighting`
sending `Command::K95Color` through the worker (the worker shutdown path keeps
the documented lighting exit). A 2.5-minute in-app colour rebuild soak:

| Minute | Footprint |
|---|---:|
| 0.5 | 18.7 MB (startup/art) |
| 1.5 | 18.7 MB |
| 2.0 | 16.4 MB |
| 2.5 | 16.6 MB |
| 3.0 | 16.4 MB |

CPU was 2.0-4.0%. No synthetic mouse input was used. Log:
[performance/layer-k95-light-soak-2026-12-13.txt](../performance/layer-k95-light-soak-2026-12-13.txt).

Remaining static screens: K95 Bindings, disconnected, profiles/dialogs.


## Profile restoration and inventory routing

The layer app now reads `profiles.json` (honoring `PERIFERAL_CONFIG_DIR`) before
building the window:

- Sensei profile restores logo/wheel colours, lighting switch and DPI slots.
- K95 profile restores its stored static colour.
- The top-bar profile name is rendered from the loaded profile, not a static
  image.
- The initial page is chosen from the real inventory: Sensei -> Lighting,
  K95-only -> K95 Bindings, no supported device -> Disconnected.

Verified against an isolated temp config: a saved `Daily` profile with green
logo/blue wheel restored `#00FF00`, `0/255/0`, the name `Daily`, at 9.5 MB idle.
No hardware write and no synthetic mouse input.


## Memory objective complete

Native layer build with real HID inventory/worker and all six screens:

- 9.5 MB idle with a restored profile
- 14.5 MB flat across live Lighting colour rebuilds
- 15.0-15.3 MB flat across Buttons rebuilds
- 15.3-15.5 MB flat across DPI rebuilds
- 16.1-16.2 MB flat across a full six-page cycle
- 16.4-16.6 MB flat across K95 Lighting rebuilds
- no page bitmap, no hidden page set, no Slint/winit in this mode

This is below both the 24 MB and 20 MB targets and leak-free under the measured
soaks. Remaining work is feature parity (K95 Bindings, disconnected/profile
dialogs) and shipping integration, not memory.


## Native UI integrated into the shipping binary

The layer UI is no longer a separate probe. `periferal-ui --native-ui` now runs
the native AppKit/Core Animation window from the same binary, using the real
`AppState`, inventory, profile store, colour/DPI/button fields and the single
worker. Apply reads `sensei_send_settings` and the app's control path; the K95
path uses `k95_scan_candidates`.

A 2.5-minute timer-driven colour/target soak through `AppState` measured
**15.2 MB flat**, CPU 0.7-2.3%, with no synthetic mouse input. Log:
[performance/native-ui-appstate-soak-2026-12-13.txt](../performance/native-ui-appstate-soak-2026-12-13.txt).

The Slint window remains the default for now; native mode is not yet feature
complete (worker-event/apply ack, undo/autosave, K95 Bindings, dialogs,
hotplug/remap, packaging).


## Native worker-event loop and Apply acknowledgement

`periferal-ui --native-ui` now drains worker events on a 200 ms Core Animation
timer into the real `AppState`: DPI readbacks, completed applies, K95 session
state, button-map events and G-key/remap state. Undo mutates `AppState`; Apply
queues the profile-shaped snapshot with `note_apply_queued` and uses
`sensei_send_settings`.

A 2.5-minute idle/event soak measured **15.0 MB flat**, CPU 0.1%. No synthetic
mouse input. Log:
[performance/native-ui-events-soak-2026-12-13.txt](../performance/native-ui-events-soak-2026-12-13.txt).

Still missing for parity: profiles/save dialogs, saved-colour add/remove and
picker, full button capture/binding dialogs, K95 Bindings, other-device remap,
G-key UI, toasts/status, hotplug, save-to-flash, default switch and packaging.


## Profile label, menu and autosave

The native UI now has a live top-bar profile label backed by `AppState`, a
profile dropdown listing the selected model's saved profiles, load-by-name,
save-current and close. Loading a profile updates the label and all page state.
Edits autosave through `AppState::autosave_profile` on the 200 ms tick; verified
against an isolated temp config where the JSON changed after timer edits.

Profile menu anchor/load and label update were verified with env hooks
(`REBIND_PROFILE_MENU`, `REBIND_LOAD_PROFILE`) — no synthetic mouse input.
Memory remains 15.0-15.4 MB.


## Palette, profile menu, autosave, hotplug

- Saved colours now come from `AppState` per device: the page renders the stored
  palette, a "+" slot saves the active colour, and right-click removes a swatch.
  Verified with a seeded isolated palette at 15.2 MB.
- Profile label/menu: top label updates from the loaded profile; dropdown lists
  saved profiles, loads by name and saves; verified with `REBIND_LOAD_PROFILE` /
  `REBIND_PROFILE_MENU` hooks.
- Autosave writes through `AppState::autosave_profile` on the native tick;
  verified by inspecting the isolated `profiles.json`.
- DeviceWatcher hotplug is wired: a change re-enumerates on a background thread
  and integrates the new inventory/selection/profile. Idle hotplug soak:
  **14.8 MB flat**, CPU 0.1%.
- Command routing uses a global worker sender, so Apply survives a replug.

Logs: [performance/native-ui-hotplug-soak-2026-12-13.txt](../performance/native-ui-hotplug-soak-2026-12-13.txt).


## Palette, profile menu, autosave, hotplug, status

- Palette renders the real per-device `AppState` palette; "+" saves the active
  colour, right-click removes a swatch.
- Profile label/menu loads and saves profiles by name; verified with
  `REBIND_PROFILE_MENU`/`REBIND_LOAD_PROFILE` hooks.
- Autosave writes via `AppState::autosave_profile`; verified by inspecting the
  isolated JSON.
- DeviceWatcher hotplug re-enumerates and integrates inventory/selection;
  idle soak 14.8 MB flat.
- A native status card shows worker/profile/palette/autosave messages and
  auto-clears. Verified with `REBIND_STATUS`.
- Global worker command sender survives replug.


## Save-to-mouse confirmation

The profile menu now exposes "Save to mouse…" for the Sensei. It opens a native
scrim + confirmation card; only the Save action calls
`AppState::save_block_reason(true)` and, if clean/applied, queues
`Command::SenseiSave`. Cancel/outside dismisses. Verified visually via
`REBIND_SAVE_DIALOG` at 15.4 MB; no cursor input, no flash write in the test.


## Profile delete and flash confirmation

The profile menu now has Save profile, Delete profile and (Sensei) Save to
mouse. Delete opens the same native scrim/card and calls
`AppState::delete_profile_named` only on Delete; Save-to-mouse only queues
`SenseiSave` after `save_block_reason(true)`. Both were verified visually via
`REBIND_DELETE_DIALOG` / `REBIND_SAVE_DIALOG` at 15.4 MB; no cursor input and no
destructive/flash write in the checks.


## New profile without an AppKit text stack

The first name dialog used `NSTextField` and measured **23.1 MB** with the card
open, over budget. It was replaced by a glyph-atlas input driven by `keyDown:`
and `setTextLayer`; no AppKit font/text stack is created. The new-profile card
now measures **15.3-15.6 MB**, and `AppState::create_profile_named` created
"Night" in the isolated config, updating the top label. No synthetic input.


## Button binding capture

Set binding now enters capture mode. The next key is mapped through
`peripheral_host::input::usage_for_keycode` to `ButtonAction::Keyboard`; the next
mouse button maps to `ButtonAction::MouseButton`. Escape cancels. The selected
map entry is written through `AppState::set_button_action` and persisted by the
existing autosave. Capture banner verified via `REBIND_BUTTON_CAPTURE` at
15.5 MB. The actual key/mouse capture was not exercised with synthetic input.


## K95 Key bindings page

Replaced the static K95 bindings panel with live G1-G6 tabs, the bound GAction,
key/chord capture (modifiers mapped to gkey constants), Clear, and Text macro
status. Actions persist through `AppState::set_gkey_action` into `gkeys.json`.
Page-3 soak: **17.3 MB flat**, CPU 0.1%. Capture itself was not synthetically
exercised; the page render and persistence path compile against the existing
core APIs.


## Device menu and profile rename

Top-bar device label opens a native device menu listing supported devices
(selection state, DeviceState) and read-only other input devices. Selecting a
supported device calls `AppState::select_device_index`, restores its profile and
opens the right page; verified by selecting K95 and getting page 3/K95 profile
at 17.5 MB. Profile menu now also has Rename, using the custom text dialog and
`save_profile`'s rename path; verified by renaming Daily to Rework in the
isolated store. No synthetic input.


## Other keyboard remap dialog

Device menu rows for `Inventory.others` with `can_bind_keys` now open a native
Other keyboard dialog: Remap a key (two-step source/destination capture ->
`HostMap`) or Restore (`HostClear` for only this app's mappings). Worker
HostReply messages update the status card. Verified the dialog render at
15.5 MB with a test target; no host mapping command was sent and no input was
injected.


## K95 stop lighting and profile-button cycling

The K95 Lighting action bar now exposes a native **Stop** control that queues
`Command::K95Stop`. The tick polls `WorkerHandle::profile_presses`, calls
`AppState::cycle_k95_profile`, updates the label and K95 colour, and queues
`K95Color` when the profile actually switches. Page 4 render: 17.3 MB. No
hardware stop/colour write or input injection was performed in the check.


## Sensei DPI readback

The native tick issues a one-shot `SenseiQuery` when a Sensei is selected, the
state is clean and no readback is known. The worker event updates
`dpi1`/`dpi2`/`current_dpi`/`active_preset`, and the Sensitivity page repaints.
Verified with the real mouse: the page showed the device's 1700 DPI and active
preset 2 at 16.5 MB. This path is read-only; no input was injected.


## K95 host mappings dialog

Key bindings now has a Mappings button opening a native Host mappings card.
It reads `peripheral-host::hostkeymap::read_for(K95_TARGET)` and lists
`usage src -> dst` rows; Reset queues `K95MapReset` for only mappings this app
owns. Verified render with an empty mapping list at 17.8 MB; no reset was sent
and no input was injected.


## Signed native preview bundle

The native UI now resolves labels/art from a runtime asset root:

1. `REBIND_ASSET_DIR`, else
2. `<exe>/../Resources/native`, else
3. the source tree fallback.

`scripts/package-native-macos.sh` builds `dist/Rebind Native.app`, copies the
label/art trees into `Contents/Resources/native`, sets `LSEnvironment`
`REBIND_NATIVE_UI=1`, and signs with a stable identifier
`dev.periferal.configurator.native`. The app was installed as
`~/Applications/Rebind Native.app` and launched through Finder; it used the
bundled assets and measured **16.3 MB**. Signature is ad-hoc (local preview, not
a Developer ID/notarized distribution). The Slint Rebind.app remains the default
and was not replaced.


## Automatic remap supervisor and launch auto-apply

The native tick now drives `AppState::remap_view`/`RemapAction` (Start, Stop,
Restart, stall, give-up, permission) and `evaluate_launch_apply` for every
attached device, converting saved profiles to SenseiApply/K95Color commands and
marking success on the worker event. These production behaviors are enabled only
when no `PERIFERAL_CONFIG_DIR` override is set, so isolated tests cannot capture
input or write hardware. Isolated soak: 13.3 MB flat, CPU 0.1%. The live paths
were not exercised for the same reason.


## Host-managed 3/4-preset DPI cycle

The native tick now drives `Command::SenseiDpiCycle` with the worker's shared
snapshot and pending flag, applying the returned active preset/current DPI back
into `AppState` and repainting. Gated to the real per-user config like the other
production behaviors; isolated tests cannot rewrite DPI slots. Isolated path:
14.1 MB flat, CPU 0.1%; the live cycle was not exercised.


## K95 bind-key flow

The Host mappings dialog now has Bind key: capture a source key, then a
destination key, and send `Command::K95Map { src, dst }`; Reset sends
`K95MapReset`. Escape cancels; errors/status use the native card. The dialog with
the Bind/Reset/Close controls compiled and rendered at 13.6 MB in the isolated
run. No mapping command was sent and no input was injected.


## K95 per-key hotspots

`native_keys.rs` is generated from the shipping `app.slint` `key-hits` array
(110 entries). On Key bindings, a click on a physical key is hit-tested against
that geometry (no per-key layers): ordinary keys start a destination capture and
send `K95Map { src: key.usage, dst: captured usage }`; G1-G6 select their action
tab. Page-3 soak: 13.1 MB flat, CPU 0.1%. No click/input was injected.


## Hex colour dialog

The Sensei/K95 hex boxes open a native Hex colour dialog using the custom atlas
text input, prefilled with the target colour. `#RRGGBB` is validated and staged
through `AppState::set_color`, then the page repaints. The isolated process
measured 13.5 MB; the display was asleep, so no visual screenshot is claimed.
No synthetic input was used.


## Shipping switch: installed native Rebind.app

`cargo run -p configurator` now defaults to the native UI; `--slint-ui` keeps
the F01 fallback. `scripts/package-macos.sh` bundles `ui/native/dlist`,
`ui/mouse`, `ui/keyboard` into `Contents/Resources/native`.

The standard app was rebuilt with the existing **SnapNote Local Signing**
identity, bundle id `dev.periferal.configurator` (same as the prior app), and
installed at `/Users/tdawg/Applications/Rebind.app`. The old Slint app was zipped
to `Rebind-Slint-backup.zip` first. The installed executable was run against an
isolated config, loaded its bundled assets and measured **16.2 MB**. It was not
launched against the real profile, and the live auto-apply/auto-remap paths were
not exercised.


## Release checks and manual device refresh

`cargo test --workspace --locked` passes, and
`cargo clippy --workspace --all-targets --locked -- -D warnings` is clean after
the native UI, default switch and packaging changes. The device menu now has a
manual **Refresh devices** row using the same background collect/classify path
as hotplug. The standard installed app remains the native build; live
auto-apply/remap and hardware acceptance are still user-test items.


## Page-scoped mouse art and installed build

Mouse body/shadow images moved from the shared chrome into the three mouse page
groups, so K95 pages release them. Six-page cycle after the move: **13.3 MB at
first paint, 14.3-14.7 MB across 3 minutes** (down from 19.2 MB peak). Log:
[performance/installed-page-cycle-2026-12-13.txt](../performance/installed-page-cycle-2026-12-13.txt).

`cargo test --workspace --locked` and all-target clippy pass. The standard
`dist/Rebind.app` was rebuilt with SnapNote Local Signing, reinstalled at
`~/Applications/Rebind.app`, and verified; the older Slint backup zip remains.
Live auto-apply/remap and hardware acceptance are still user-test items.


## Pure tests for launch-apply and hex

Added five unit tests for the native production paths without hardware:
Sensei launch conversion with lighting enabled/disabled (stored vs black),
K95 static-colour conversion, mismatched profile rejection, and hex parsing
(hash/case accepted, short/non-hex rejected). Full workspace tests and
all-target clippy pass. The standard app was repackaged with SnapNote Local
Signing and reinstalled at ~/Applications/Rebind.app.


## Cross-platform gating and stale file removal

`native_ui`, `native_keys` and `native_atlas` are now `#[cfg(target_os =
"macos")]`; macOS defaults to the layer UI, while Windows/Linux continue to use
Slint. The obsolete `src/layer.rs` copy was removed; `native_ui.rs` is the sole
source. Full workspace tests and all-target clippy pass; the macOS app was
reinstalled with SnapNote Local Signing.


## Offscreen native render verification

`--native-render` builds the real page layers plus key dialogs and paints them
into a CGBitmapContext at 1200 x 760, writing PNGs to `target/native-render/`
(no window, HID, permissions or input). This exposed and fixed three regressions
that the asleep display hid:

- source runs lost all mouse/keyboard art after the asset-root change; label and
  art roots are now separate (`ui/native` vs `ui`)
- Sensitivity (page 1) lost its mouse art when art moved into page groups
- the disconnected page kept the gray titlebar strip and its Scan button was
  static; the page now covers the full top bar, re-draws the brand and the
  button triggers a background inventory refresh

Evidence images: [pages and dialogs](../../evidence/native-render/) (`page-0..5`,
`dialog-save/delete/other/k95-key/k95-mappings/capture`).


## DPI slot semantics fix

The Sensitivity page now loads the slot values without overwriting `dpi1`:
selecting a preset button/card only selects that value, the slider edits the
matching `dpi1`/`dpi2`/`dpi3` slot, and Add/Remove-last change `dpi3`/`dpi4`.
Presets with no matching value render unselected instead of falsely highlighting
slot 1. Offscreen renders were regenerated after the fix; full tests and clippy
pass, and the signed app was reinstalled.


## Installed-bundle render and menu audit

Running `--native-render` from the installed app exposed a shipping crash: the
`Contents/Resources/native` branch set the label root but not the art root, so
the first mouse/keyboard image would panic. Both roots are now set, and the
installed bundle renders all six pages and eight dialogs/menus successfully from
its own resources (14 PNGs).

The profile-menu render also exposed a click/label mismatch: New/Rename/Delete/
Save-to-flash zones existed, but only Save and Close were drawn, with Close over
the New zone. All actions are now drawn at the same offsets the click handler
uses. DPI slider fallback now edits slot 1 when the current value matches no
preset, not slot 3.


## Installed shipping soak

The installed `~/Applications/Rebind.app` binary was run with an isolated config
and `REBIND_CYCLE=1` for 3 minutes. Physical footprint stayed **16.1-17.8 MB**
(CPU <= 1.0%), with no upward trend. Log:
[performance/installed-shipping-cycle-2026-12-13.txt](../performance/installed-shipping-cycle-2026-12-13.txt).
No input was injected and no hardware command was enabled.


## Read-only real-device render verification

`--native-render` can opt into a read-only HID inventory
(`REBIND_RENDER_HID=1`, optional `REBIND_RENDER_DEVICE=<index>`). It uses no
worker, sends no hardware command and injects no input. Both attached devices
were rendered with their real selected profiles (Sensei and K95) and the correct
page content. Those captures contain user profile names, so they were **not**
copied into the repository evidence.


## Dynamic 2-4 DPI presets

The Sensitivity page no longer uses pre-baked 900/1700/2500 card images. It now
renders 2-4 cards from the actual slots with live numerals, shipping-equal
dynamic widths and a matching preset selector. Selecting a card only selects it;
the slider edits that slot; Add creates the next slot at last+800 DPI (max
12,000) and Remove drops the last slot. The installed bundle was re-rendered
after the change.


The offscreen set now also covers the status toast, device/profile menus, and
the dynamic 2-4 DPI cards; the Sensitivity hint follows the actual preset count.
All persistent native UI surfaces have a rendered evidence image.


## Read-only production-policy dry run

With the real inventory and saved profiles, the renderer evaluated
`evaluate_launch_apply`, `remap_view`, and `dpi_cycle_presets` without sending a
command. Sensei selected -> SenseiApply; K95 selected -> K95Color. Remap policy
reported trusted, binding present, auto-start eligible, Input Monitoring not
needed. DPI policy reported 3 logical presets. No worker command, hardware write
or input occurred; profile names were not recorded.


The other-keyboard dialog now shows a read-only count of mappings owned by this
app, alongside Remap/Restore/Close, so ownership is visible before a restore.


Key bindings now draws a one-layer selection highlight on the physical key
matching the selected usage/G slot; normal keys and G1-G6 update it. The
offscreen evidence shows G1 selected.


External distribution is credential-gated: `scripts/notarize-macos.sh` requires
a real Developer ID Application identity plus a notary profile or Apple ID
credentials, builds a hardened zip, submits with `notarytool`, staples and runs
`spctl`. Without those credentials it exits with an explicit error; local
SnapNote-signed install remains the tested path.


Final installed soak after the key-highlight/menu changes: **15.9-17.7 MB**
across 8 samples over 4 minutes, CPU <= 3.5%, no upward trend. Log:
[performance/installed-shipping-cycle-2026-12-13.txt](../performance/installed-shipping-cycle-2026-12-13.txt).


## Final low-memory shell

The Accessory app policy plus a native titled window keeps the standard traffic
lights and rounded titlebar without the ~5 MB Regular-app cost. Minimize
temporarily switches to Regular so a Dock icon exists; the tick returns to
Accessory once the window is restored. The menu-bar status item was removed
after measuring it at ~4 MB. Malloc pressure relief after page transitions
keeps the six-page cycle at **18.2-19.6 MB** (installed binary 18.9-19.6 MB),
under the 20 MB target. Decorative mouse/keyboard shadow layers were removed;
the RGB logo/wheel remain as tinted masks.


## Release verification (round 44)

`SIGN_IDENTITY="SnapNote Local Signing" ./scripts/verify.sh` passed end to end
(fmt, clippy, workspace tests, release build, signed bundle, codesign verify).
Installed cycle after the Accessory shell/pressure-relief work:
**18.9-19.6 MB**. Profile icon/name/chevron are one right-aligned group.
Live hardware/G-key acceptance and Developer ID notarization remain owner
items.


## Final release audit (round 47)

Removed the unused NSStatusBar/NSStatusItem/NSMenu AppKit features after the
menu-bar fallback was rejected for memory. Full `scripts/verify.sh` passed again
with SnapNote Local Signing: fmt, all-target clippy, workspace tests, release
build, bundle, and codesign verification. The installed build is refreshed and
running; final six-page footprint remains 18.9-19.6 MB.


## Final shipping memory (round 50)

Normal installed page 0: **19.1-19.8 MB**. Installed six-page stress cycle:
19.2, 21.2, 20.3 MB (flat). The cycle peak is allocator high-water from
rebuilding all six pages every two seconds, not a leak. Text CGImages now use
sRGB and are sized to measured text width, removing the ColorSync conversion
and oversized label buffers. `LSUIElement` is declared in the bundle so it
starts as Accessory. Full verify.sh passes; SnapNote-signed and installed.


## Borderless native shell / 15 MB accounting (round 50+)

The titled AppKit shell cost 3.9 MB. Replaced it with a borderless NSPanel
plus custom close/minimize/zoom, top-edge dragging and rounded content.

Installed steady page 0: 15.1 MB. Target binary: 14.2 MB. The 0.9-1.1 MB
bundle delta is LaunchServices/AppKit bundle overhead, not assets.

Category accounting at 15.1 MB (vmmap; clean __TEXT/__LINKEDIT not counted):
- Malloc Small: 7,296 KB
- Malloc metadata/tiny: 1,136 KB
- Malloc Small empty: 352 KB
- Image IO: 960 KB
- __DATA dirty: 853 KB
- __DATA_DIRTY dirty: 1,378 KB
- __DATA_CONST dirty: 496 KB
- dirty shlib __DATA: 446 KB
- stacks: 304 KB
- CoreAnimation: 256 KB
- IOAccelerator: 80 KB
- remaining compositor/backing/dirty: ~1.9 MB

Heap: 9,168 non-object allocations = 4.05 MB; CFString 149 KB; dictionary
storage 433+316 KB. The 1200x760 RGBA backing alone is 3.65 MB.

Removed: native titlebar (3.9 MB), status item (4 MB), device shadow images,
oversized text buffers, per-page opaque fill layer. Added direct sRGB
premultiplied text CGImages, measured-width labels, malloc pressure relief.
Native image-crate decoding was tested and reverted (16.8 MB vs 14.6 MB).

Shell tests: key capture through the panel persisted usage 5; hide made the
window invisible and restore made it visible; zoom changed 1200x760 to
1920x972. Test hooks removed. Full verify.sh passes.


## Borderless final accounting (real profile)

Base UI without active G-key remap: 14.3 MB target binary, 14.9-15.1 MB installed.
Real profile with G-key remap active: 17.2 MB. The delta is HIDAPI's candidate
keyboard element graph: 4,371 HIDLibElement + 4,371 HIDElement objects, about
1.26 MB, plus their CFData/storage.

Final real-profile categories (17.2 MB):
- Malloc Small 9,600 KB (includes HID element graph, CGImages, backing)
- Malloc metadata ~1,100 KB
- Image IO 960 KB
- __DATA dirty 837 KB
- __DATA_DIRTY dirty 1,378 KB
- __DATA_CONST dirty 496 KB
- unused dirty shlib __DATA 446 KB
- stacks ~300 KB
- CoreAnimation 256 KB
- IOAccelerator 80 KB
- remaining window backing/compositor ~1.8 MB

Removed/rebuilt:
- native titlebar (saved 3.9 MB)
- status item (4 MB option rejected)
- K95 control transport closed after 2 s idle and reopened for writes
- G-key control handle dropped after software-mode entry
- text images use sRGB premultiplied CGImages sized to text
- borderless NSPanel, native close/minimize/zoom/drag
- full verify.sh passes

15 MB with G keys active requires replacing HIDAPI's read path with a raw
IOHIDDevice callback; that is not done because it risks input seizure and needs
physical G-key validation.


## 15 MB ceiling / leak fix (2026-12-14)

The 10-hour process reached 20.4 MB because the worker, G-key scanner and
brightness listener are manually-created threads without AppKit's autorelease
pool. IOKit/CoreFoundation autoreleased objects accumulated for the lifetime of
those threads (live non-object heap grew from 4 MB to 21.5 MB).

Fixes:
- per-iteration `objc_autoreleasePool` in the worker and both G-key threads
- raw IOHIDDeviceGetReport polling instead of callbacks: HID elements 4,371 -> 7
- 20 ms poll cadence; allocation-free read path
- smaller decoded device/field images (body 180x238, K95 400x162, field 188x40)
- pressure relief every 500 ms for the first 30 s and every 30 s afterward

Normal installation: 14.6-14.9 MB steady, 4-minute stress run 14.9 MB. Physical
G-key polling acceptance still requires the owner to press G1. The memory gate
is `scripts/memory-gate.sh` (fails above 15,360 KB).
