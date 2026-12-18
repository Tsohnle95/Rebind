# Status

## Brightness chatter and App Nap fix (2026-12-17)

Observed live while the native window was occluded: repeated `0x03` bit-71
reports (94 brightness batches cycling through off) advanced the K95 lighting
without a physical lighting-key press; `report`/`signal` latencies up to
205 ms and multi-second writes showed background throttling. Root causes in
Rebind: both readers acted on every raw rising edge with no held-key or
release validation, so bounce/firmware pulses stepped the cycle through Off
(black); and `native_ui::run` skipped the App Nap opt-out the Slint path
requested. Both readers now pass listed keys through `KeyPressGate` (40 ms hold,
120 ms quiet release) before signalling the worker, and the native path requests
the same process-lifetime opt-out with a warning when macOS refuses it. The
worker also keeps the K95 control transport open while a lighting session owns
the keyboard instead of closing it after 2 s idle; the live log's first press
after idle logged a 2296 ms synchronous HID reopen while later presses took
11-16 ms. Fixture tests cover repeating streams, short blips, genuine
press/release cycles, the warm-transport idle path and the warning gate;
physical K95 behavior after the fix remains unverified.

---

## Native UI shipping checkpoint (2026-12-13)

The macOS GUI now defaults to the native Core Animation layer UI in
`crates/configurator/src/native_ui.rs`; `--slint-ui` retains the F01 Slint
window and Windows/Linux continue to use Slint. The stale `src/layer.rs` copy
was removed. The native UI shares `AppState`, profiles, palettes, the single
device worker, hotplug refresh, launch/selection auto-apply, the G-key remap
supervisor, host DPI cycling, K95 lighting/remap/mappings, permission shortcuts
and save-to-flash gating.

Packaging/install: the standard `Rebind.app` bundles
`Contents/Resources/native`, is signed with the existing **SnapNote Local
Signing** identity (`dev.periferal.configurator`) and is installed at
`~/Applications/Rebind.app`; the previous Slint app was backed up as
`Rebind-Slint-backup.zip`. Distribution is local/ad-hoc, not Developer
ID/notarized.

Verification: full workspace tests and all-target clippy pass. The installed
six-page cycle with an isolated config measured **16.1-17.8 MB** with no upward
trend. `--native-render` offscreen-paints all six pages, profile/device menus,
dialogs, capture banner and status toast to PNG; it also supports a read-only
real-device inventory (`REBIND_RENDER_HID=1`) and reported the production
policy would apply SenseiApply/K95Color, with remap auto-start eligible and
three logical DPI presets, without sending a command or injecting input.

Open: live owner-observed hardware writes/G-key capture, richer K95/other-device
inspector parity, and Developer ID/notarized distribution. The historical
checkpoints below describe the prior Slint window and remain for the hardware
record.

---

Latest discovery checkpoint (2026-12-12): discovery no longer assumes two
models. `collect` drops hidapi's empty-string serial (the Sensei 310 has no USB
serial at all, so every serial-less unit used to share one identity token) and
enriches each collection with IORegistry `Transport` / `Built-In` /
`LocationID` through the `DevSrvsID:` path hidapi already exposes — read-only,
no second HID context, no open. `Inventory.others` now carries one row per other
attached pointer/keyboard (the Mac's internal keyboard/trackpad is one row with
11 collections, marked built-in) instead of a `0000:0000  als collections=17`
bucket, and housekeeping services on vendor pages are excluded. Hotplug matches
`IOHIDDevice` rather than `IOUSBHostDevice`, so Bluetooth arrival wakes the app
instead of waiting for the 5 s poll. Host key remapping is per device:
`HostTarget` (VID/PID + optional serial), `apply_for` / `read_for` /
`remove_source_for`, and `host-keymap.json` schema 2 with a schema-1 migration
that attributes old entries to the K95. The CLI exposes it as
`periferal keymap [--device <vid:pid>] [--serial <s>]`. The window still binds
only the K95; the generic dialog is the next card. `cargo test --workspace
--locked` 283 configurator / 76 core / 38 host / 3 CLI, clippy and fmt green.

Window checkpoint (2026-12-12, same session): the generic path now has a UI.
The header's Devices dialog gained an "Other input devices (n)…" footer row and
the no-device page points at attached hardware instead of dead-ending on the
two supported models. The new dialog lists every other pointer/keyboard with
transport and a "keys rebindable / read only" reason, and a bindable row opens
the two-step capture (press the key to remap, press its replacement) with
Restore and Back. Both requests go through the worker as `Command::HostMap` /
`HostClear` and answer on a `HostReply` channel, so no device `Event` is
invented and the one-writer rule holds. `still-modal-other-devices` and
`still-modal-other-keys` are captured offscreen; the Devices panel's footer row
moved its × down 28 px and the render harness's hard-coded close hit was
updated to match (the toast assertion had been failing on that stale hit, not
on the toast). A live run of the generic engine on the K95 (F13→F14, temporary
config dir) applied, listed, restored and left an empty schema-2 ownership
record; the K95 window path is the same `apply_for(K95_TARGET, …)` code.
`cargo test --workspace --locked` now 286 configurator / 76 core / 38 host /
3 CLI, both render-evidence tests, clippy and fmt green. No second keyboard has
been rebound end to end; that remains an owner-observed row in GAPS.md.

Latest window checkpoint (2026-12-11): the shipping window in
`crates/configurator/ui/app.slint` was replaced with the measured F01 "Still"
design from `Aperture-Focus.html#11-0`. It is a fixed 1200 × 760 instrument with
the six reference screens, the profile/device pickers, the inline hue field and
editable hex, saved-colour swatches, the G-key inspector, and the
permission/macro/flash/capture dialogs. The six reference pages and the dialog
states are captured offscreen at 1:1 and compared with Chrome in
`evidence/ui-f01-still.md`; the residual delta is the SF Pro vs Helvetica Neue
glyph raster (geometry is measured and tested). The pre-F01 window is frozen in
`ui/legacy.slint` solely for `--layout-lab`. `cargo test --workspace --locked`
(287 configurator tests, 3 ignored render evidence tests), clippy and fmt are
green; `--self-check` opened a real window at 1200 × 760 content. Hardware rows
below are unchanged by the presentation port.

Active card / last completed card: 10 (release usable; cards 01, 03-requires, 06, 07-persist, 08-termination, 09-requires have their earned boxes ticked; hardware-dependent pass/measure rows remain explicitly awaiting hardware)
Project paths and exact build/test commands:
  Repo: /Users/tdawg/code-repositories/Rebind (github.com/Tsohnle95/Rebind)
  Build/test (sandbox): `source scripts/env.sh && cargo test --workspace --locked` and `cargo build --workspace --release --locked`
  Lint: `cargo clippy --workspace --all-targets -- -D warnings` (clean). Package: `./scripts/package-macos.sh`.
  Window: `cargo run -p configurator`; headless checks: `./target/release/periferal-ui --self-check`, `--bench-json <file> --bench-idle-seconds <s>`.
  Hardware CLI: `periferal inventory --probe`, `fw`, `sensei-apply`, `sensei-logo`, `sensei-button`, `sensei-dpi-count` (read-only), `sensei-dpi-window` (rigid-stop measurement, read-only), `k95-color`, `k95-leave`, `k95-keymap`, `k95-debug`.
  CI: `.github/workflows/ci.yml`; latest three-OS green run 46723414468 on macos-26/aarch64, windows-2022/x86_64, ubuntu-24.04/x86_64. Later commits (DPI readback, host-remap fix/tests, verification refresh) have Windows/Linux green and macOS queued on GitHub runner capacity (latest run 46751184947 queued). Local verify.sh is green.
Accepted decisions and invariants relevant to this card:
  - Report payload excludes HIDAPI's leading report-ID byte; fixtures assert payload and framed bytes.
  - One physical device -> one row; control collection by measured usage (Sensei ffc0:0001 if0, K95 ffc2:0004 if1); ambiguous/missing => read-only.
  - One writer: the GUI's device worker serialises every HID write; Session adds generation fencing, bounded queue, coalesced previews, FIFO Apply/Save.
  - HIDAPI is initialized once on the main thread and every enumeration/open is serialized through one global context (hidapi's macOS backend keeps one global IOHIDManager scheduled on the initializing thread's run loop; concurrent/off-main enumeration corrupted CF state and crashed).
  - No persistent writes without a safe documented path: K95 onboard save not implemented; Sensei Save exists but requires an applied Sensei change and a fresh explicit acknowledgement.
  - macOS host key remap uses the documented UserKeyMapping service property, preserves foreign entries and records ownership; only owned entries are removed.
  - Slint GPLv3 option: configurator is GPL-3.0-only, other crates MIT/Apache-2.0.
  - GUI launches place the window on the AOC when a non-built-in display is found; `--self-check`, `--bench-json` and `--place-on-aoc` keep the placement watchdog running, and the main display is only the fallback.
Platform milestone / OS build / target triple / UI renderer: macOS 27.0.1 (26A434) arm64 (Mac15,6), aarch64-apple-darwin, Slint 1.19.1 Winit + software renderer
Device / VID:PID / transport / firmware / HID backend:
  Sensei 310 1038:1722, vendor iface 0 (OUT 64, FEATURE 262, IN 64, unnumbered), firmware 1.24, HIDAPI 2.6.7 shared open.
  K95 Platinum 1b1c:1b2d, vendor iface 1 (OUT/FEATURE/IN 64, unnumbered), firmware 3.41 (bootloader 0x0303), HIDAPI 2.6.7. Output write reaches the board; identity reply is latched in the FEATURE report.
Feature state: planned | fixture passed | hardware pending | hardware passed | blocked
  - Inventory/discovery/descriptors: fixture + real hardware observed; device list + selection and mouse replug row refresh passed physically (2026-11-30).
  - Sensei firmware query: fixture + hardware passed. Sensei logo/wheel/DPI: fixture + USB + **hardware passed** (green logo + blue wheel simultaneous, DPI toggle changed speed, 2026-11-30). Buttons: fixture + USB + **hardware passed** (side button typed 'b', other buttons/click fine), restored to default; Save: fixture passed, not sent (flash).
  - K95 firmware query: fixture + hardware passed. K95 static colour + mode exit: fixture + USB + **hardware passed** (all keys blue, typing worked in software mode, onboard lighting returned; 2026-11-30). App shutdown path additionally unit-tested with an injected transport: exactly the 20-packet colour plan, then exactly two `07 04 01` exit packets on Shutdown; K95Stop does not duplicate them.
  - K95 hardware remap: blocked (absent in firmware). Host-only remap: root cause was a CLI bug (raw usage 4/5 instead of Apple's 0x700000000|usage); fixed and physically proven: `aaaa` -> `bbbb`, Shift+A -> capital B, built-in keyboard typed `aaa` unaffected while active, auto-restore cleared the property, no TCC prompt. Holding L with no mapping opens the macOS accent picker, so the earlier no-repeat is Press-and-Hold, not the mapping. G1 hides the cursor while held and produces no keyboard usage; G-key bindings are exposed as unavailable. Host remap remains CLI-only/experimental; the window does not offer it. Card 05 complete.
  - G-keys, per-key/LightEdge, K95 onboard save: unavailable/blocked by design.
  - G-key scan control: K95 panel has SCAN G-KEYS / STOP SCAN using software input mode and bits 120-125; no timed captures. Pending owner-triggered result before binding implementation.
  - UI/profiles: the Sensei panel has "Set current DPI", "Read device DPI", side-button remapping, and multiple named profiles per device with load-by-name and stored names shown (button 1-8, action, usage/button, full-map send and restore-default). Selecting the Sensei auto-reads `0x92` so Current preset DPI matches the active preset. A placement watchdog keeps launches on the AOC. Otherwise implemented and owner-verified (two selectable rows, stored green/blue values shown, mouse replug row returned, clean window close left zero processes). The window auto-selects the first device on launch (mouse listed first) so the controls are visible immediately; the saved profile is loaded as part of that refresh (an ordering bug that showed "Default" instead of "Daily" was found with the new self-check readout and fixed). The K95 panel's "Exit software lighting" button is always enabled, so a keyboard left lit by a crash can be recovered without quitting or replugging. Theme palette + Apply-enabled fixes applied after the session. Save requires the overwrite acknowledgement plus a completed Sensei apply (or a button-map send the transport accepted) for the selected device, so a fresh launch cannot flush RAM state this app never staged; the acknowledgement is cleared after every queued save, on selection change and after loading a profile (the applied state is dropped with the selection), and a colour-only Apply omits the button map unless a binding was changed in this session. K95 last-applied records the colour actually sent. The device list is a native StandardListView (keyboard/arrow navigation, accessible list roles) and colour/DPI/profile controls carry accessible labels. App tests cover profile round-trip, corrupt file, undo and the worker packet sequences. The Side Buttons page is now responsive: the binding card has a fluid 300–380px width, its header keeps the close control inside the padding, and below a 1160px window the card stacks under a centred mouse board (the window minimum is 980px). The action bar is pinned outside the page scroll so APPLY/SAVE stay reachable at short heights, tabs are content-sized, and page content has bottom padding so its last line clears the viewport. The flash control reads "Save to mouse flash" with a hint that the write cannot be undone or read back. Evidence: evidence/ui-binding-card-before-2026-12-03.png and evidence/ui-binding-card-after-2026-12-03.png.
  - App-state tests (14): profile round-trip through a fresh state, missing directory defaults, corrupt file warning with file untouched, undo, save gating (refused before any apply, allowed after a completed apply or button-map send) and button-map omission for a colour-only apply.
Files and symbols changed (this session):
  crates/peripheral-core/src/{sensei,k95,session,ids,codec,transport,fake,hid_report,profile,util}.rs
  crates/peripheral-host/src/{discover,hid,notify,store,hostkeymap}.rs
  crates/periferal-cli/src/{main,hw}.rs
  crates/configurator/{src/main.rs,src/worker.rs,src/bench.rs,ui/app.slint,build.rs}
  scripts/{env.sh,package-macos.sh,verify.sh}; .github/workflows/ci.yml; GAPS.md
  LICENSE, LICENSES/{GPL-3.0-only,Apache-2.0,MIT}.txt, THIRD-PARTY-NOTICES.md, RELEASE-NOTES.md
  evidence/{inventory,hardware,performance,runs}, evidence/{sources,capability-transport-table,acceptance-matrix,packaging,performance}.md
Last verified command, result, and evidence path:
  `cargo test --workspace --locked`: 108 tests (27 configurator + 58 core + 23 host), all pass; `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo fmt --all --check` clean. (The release build was last verified before this change.)
  Firmware on hardware: Sensei `24 01…` -> 1.24; K95 feature reply `000e01000001010001290303031c1b2d1b…` -> 3.41. evidence/hardware/firmware-query-macos-aarch64.json, evidence/hardware/k95-transport.md.
  Bench: 10 launches, first window median ~280 ms (243-668), physical footprint median 35.8 MiB (34.7-69.3), resident ~109 MiB, event-loop p95 ~0.018 ms, 0 idle worker commands. Five-minute idle on the AOC panel: 35.14 MiB, 952 ms CPU (0.32% of one core), 0 worker commands, +288 KiB, UI p95 0.017 ms. evidence/performance.md + runs/ + bench-idle-300s.json.
  Stability: `periferal soak --seconds 90 --threads 4` = 20,782 enumerations + 20,782 descriptor opens, 0 failures; self-check 5/5 exit 0; window placement on the AOC (`24G1WG4`) confirmed.
  Cross-target lint: `cargo clippy --workspace --all-targets --target x86_64-unknown-linux-gnu|x86_64-pc-windows-msvc -- -D warnings` on toolchain 1.98.1 passes (fake cc/ar/pkg-config, no linking).
  `cargo test -p configurator`: 27/27 tests pass (14 app-state including save gating and button-map omission; 10 worker with injected transport: K95 20-packet plan + exactly two exit packets on shutdown, stop does not duplicate exit, Sensei apply order, button-map packet sequence, save reports the write without claiming confirmation, open-failure event; 3 G-key parser).
  `--self-check` readout: empty config -> selected SteelSeries Sensei 310, profile "Default"; saved config -> selected SteelSeries Sensei 310, profile "Daily" (auto-selection + profile load verified headlessly).
  `scripts/verify.sh`: fmt, clippy, all tests, release build, ad-hoc bundle and codesign verification pass end to end; output refreshed in evidence/build-verification.txt.
  DPI readback: `periferal sensei-settings` reports active preset/values; `periferal sensei-dpi-set --dpi-value 1000 --yes` and restore 1600 both verified by readback. Evidence: evidence/dpi-verification.md.
  DPI raw-count attempts: setting a preset does not activate it (0.981, same active preset); one hardware-button toggle with uncontrolled travel gave 0.78 (40,399 vs 31,499). The tool now stages both presets and pauses 6 s for a DPI-button press. The 2x claim is **not** made; toggle speed change is owner-observed.
  UI owner session: list/selection restored, stored green/blue profile shown, mouse replug row returned in ~5 s, clean window close left zero processes.
  Package: `codesign --verify` valid; identifier dev.periferal.configurator; bundle self-check exit 0; hardened-runtime build (`HARDENED=1`, flags adhoc,runtime) also self-checks 0; `spctl --assess` rejects the unnotarized ad-hoc bundle as expected; 12 MB app / 6.1 MB zip; licence + notice resources embedded. evidence/packaging.md.
  Owner checks 2026-11-30: Sensei logo/wheel/DPI and K95 colour/typing/restore observed working; side button typed 'b'; device list/profile/replug/clean-close verified; profile saved to Application Support. evidence/hardware/owner-checks-2026-11-30.md.
  Measurements: minimal-window baseline 25.61 MiB physical (evidence/performance/minimal-window.json); 50 simulated reconnect cycles, 0 failures, 0.0 KiB footprint delta (bench-reconnect.json); fresh and corrupted profile startup both exit 0 with the corrupt file untouched.
Physical result and recovery/restore status:
  Owner-observed on 2026-11-30 (evidence/hardware/owner-checks-2026-11-30.md): Sensei logo green, wheel blue simultaneously, pointer unaffected; DPI button changed pointer speed (800/1600); K95 all keys blue, typing worked in software mode, onboard lighting returned after the automatic exit; side button typed 'b' (default map restored, nothing saved). K95 A->B host remap had no typing effect and was removed.
  Final mouse state: logo+wheel green, DPI 800/1600, **volatile** (no 0x59 save). Profile "Daily" stored in ~/Library/Application Support/dev.periferal.configurator/profiles.json (green mouse incl. wheel, blue keyboard). Restore rules: Sensei colour/DPI/buttons without `59` revert on replug; K95 software mode exits with `k95-leave` or replug if killed.
  iCUE5's updater (`iCUEUpdateService`) was running; the iCUE app and SteelSeries services were not observed. No flash write was performed.
Release delivery: RELEASE-NOTES.md, the signed app, the zip, the capability matrix, the measured performance table and GAPS.md are all present. The remaining checklist boxes cannot advance without external inputs (see blocker).
Completed 2026-12-02: sleep/wake with the app open (window returned, both devices ready, process alive, no crash; evidence/hardware/owner-checks-2026-12-02.md). Vendor-inactive is blocked by SIP/root iCUE service: the driver toggle needs an iCUE removal/restart. Exact remaining inputs: (1) the permission-denied, unplug/vendor-inactive, VoiceOver and fresh-profile UI observations; (2) a Developer ID Application certificate + notary credentials for external distribution. None of these can be produced by code changes. The held-key and G-key questions are resolved.
Outstanding uncertainty or blocker:
  - Remaining owner-observed checks: one K95 Apply from the window, vendor services explicitly inactive, permission prompts, 50x physical attach/detach, fresh-user-profile launch, VoiceOver/keyboard navigation, sleep/wake. **No improvised physical procedures are requested from the owner any more**; these rows stay awaiting hardware.
  - DPI is **set and verified by device readback**, not hand measurement. `0x92` reports the active preset and both stored values (libratbag's `steelseries_read_settings` layout); `sensei-dpi-set` writes the active preset and fails unless the readback matches. Hardware run: active preset 2 set to 1000 DPI and restored to 1600, both confirmed. The hand-motion guide/measurement tools were removed; evidence/dpi-verification.md. Raw-count doubling is not measured and no longer used for the DPI claim.
  - Host remap needs a service-targeted retry (all K95 keyboard services or IOKit setProperty) before it can be released.
  - The window's Apply path for K95 was not physically exercised (CLI path and shared codecs were); verify once in the window before final release sign-off. (The CLI effect is proven.)
  - macOS host remap lifetime and TCC behaviour must be recorded on the tested OS; the first attempt had no typing effect.
  - Minimal shell is 25.61 MiB; full window 35.8 MiB median; proposed budget 40 MiB. Physical 50x attach/detach and first-launch-after-boot are not measured.
Checked this round (evidence already recorded): card 03 Requires (owner-agreed temporary colour, K95 harmless query, mode/exit identified), card 07 Persist (atomic versioned profiles, separation of portable/local state, partial/step reporting, no automatic flash retry; tests), card 08 termination (window close -> zero processes, persistence documented), card 09 Requires (release app + configure-and-quit/no-agent modes).
Release state: the app and CLI are usable now. `open "dist/Rebind.app"`; the saved "Daily" profile (green mouse, blue keyboard) loads on selection. Hardware rows that are not ticked are recorded as awaiting hardware in GAPS.md; they are not release blockers for the released controls.
Next concrete action, expected observation, and fallback if it fails:
  1) Do not ask the owner to improvise physical movement again. Remaining rows are documented as awaiting hardware and can be revisited only with a proper fixture or when the owner chooses.
  2) Independent work: keep the evidence and release docs current, keep CI green, and leave the DPI raw-count check explicitly unmeasured.
  3) Notarization stays pending: only local signing identities exist on this Mac (SnapNote Local Signing, untrusted HandyTerminal Dev); no Developer ID.
  4) If a future hardware check fails, preserve the failing result and the last good profile; mark that capability blocked while keeping released capabilities.
