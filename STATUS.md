Active card / last completed card: 10 (release usable; cards 01, 03-requires, 06, 07-persist, 08-termination, 09-requires have their earned boxes ticked; hardware-dependent pass/measure rows remain explicitly awaiting hardware)
Project paths and exact build/test commands:
  Repo: /Users/tdawg/code-repositories/periferal-ui (github.com/Tsohnle95/periferal-ui)
  Build/test (sandbox): `source scripts/env.sh && cargo test --workspace --locked` and `cargo build --workspace --release --locked`
  Lint: `cargo clippy --workspace --all-targets -- -D warnings` (clean). Package: `./scripts/package-macos.sh`.
  Window: `cargo run -p configurator`; headless checks: `./target/release/periferal-ui --self-check`, `--bench-json <file> --bench-idle-seconds <s>`.
  Hardware CLI: `periferal inventory --probe`, `fw`, `sensei-apply`, `sensei-logo`, `sensei-button`, `sensei-dpi-count` (read-only), `sensei-dpi-window` (rigid-stop measurement, read-only), `k95-color`, `k95-leave`, `k95-keymap`, `k95-debug`.
  CI: `.github/workflows/ci.yml`; latest three-OS green run 46723414468 on macos-26/aarch64, windows-2022/x86_64, ubuntu-24.04/x86_64 (fmt, clippy -D warnings, tests, release build, macOS package+signature+licence resources). Earlier runs 46718955749/46720731122 also green; one macOS job was cancelled by GitHub runner capacity and passed on retry.
Accepted decisions and invariants relevant to this card:
  - Report payload excludes HIDAPI's leading report-ID byte; fixtures assert payload and framed bytes.
  - One physical device -> one row; control collection by measured usage (Sensei ffc0:0001 if0, K95 ffc2:0004 if1); ambiguous/missing => read-only.
  - One writer: the GUI's device worker serialises every HID write; Session adds generation fencing, bounded queue, coalesced previews, FIFO Apply/Save.
  - HIDAPI is initialized once on the main thread and every enumeration/open is serialized through one global context (hidapi's macOS backend keeps one global IOHIDManager scheduled on the initializing thread's run loop; concurrent/off-main enumeration corrupted CF state and crashed).
  - No persistent writes without a safe documented path: K95 onboard save not implemented; Sensei Save exists but requires explicit acknowledgement.
  - macOS host key remap uses the documented UserKeyMapping service property, preserves foreign entries and records ownership; only owned entries are removed.
  - Slint GPLv3 option: configurator is GPL-3.0-only, other crates MIT/Apache-2.0.
  - Automated GUI runs (`--self-check`, `--bench-json`) position the window on a secondary display; normal launches stay on the default display.
Platform milestone / OS build / target triple / UI renderer: macOS 27.0.1 (26A434) arm64 (Mac15,6), aarch64-apple-darwin, Slint 1.19.1 Winit + software renderer
Device / VID:PID / transport / firmware / HID backend:
  Sensei 310 1038:1722, vendor iface 0 (OUT 64, FEATURE 262, IN 64, unnumbered), firmware 1.24, HIDAPI 2.6.7 shared open.
  K95 Platinum 1b1c:1b2d, vendor iface 1 (OUT/FEATURE/IN 64, unnumbered), firmware 3.41 (bootloader 0x0303), HIDAPI 2.6.7. Output write reaches the board; identity reply is latched in the FEATURE report.
Feature state: planned | fixture passed | hardware pending | hardware passed | blocked
  - Inventory/discovery/descriptors: fixture + real hardware observed; device list + selection and mouse replug row refresh passed physically (2026-11-30).
  - Sensei firmware query: fixture + hardware passed. Sensei logo/wheel/DPI: fixture + USB + **hardware passed** (green logo + blue wheel simultaneous, DPI toggle changed speed, 2026-11-30). Buttons: fixture + USB + **hardware passed** (side button typed 'b', other buttons/click fine), restored to default; Save: fixture passed, not sent (flash).
  - K95 firmware query: fixture + hardware passed. K95 static colour + mode exit: fixture + USB + **hardware passed** (all keys blue, typing worked in software mode, onboard lighting returned; 2026-11-30). App shutdown path additionally unit-tested with an injected transport: exactly the 20-packet colour plan, then exactly two `07 04 01` exit packets on Shutdown; K95Stop does not duplicate them.
  - K95 hardware remap: blocked (absent in firmware). Host-only remap: implemented + merge/restore tests, but the property had **no typing effect** on macOS 27 -> not released, window does not offer it.
  - G-keys, per-key/LightEdge, K95 onboard save: unavailable/blocked by design.
  - UI/profiles: implemented and owner-verified (two selectable rows, stored green/blue values shown, mouse replug row returned, clean window close left zero processes). The window auto-selects the first device on launch (mouse listed first) so the controls are visible immediately; the saved profile is loaded as part of that refresh (an ordering bug that showed "Default" instead of "Daily" was found with the new self-check readout and fixed). The K95 panel's "Exit software lighting" button is always enabled, so a keyboard left lit by a crash can be recovered without quitting or replugging. Theme palette + Apply-enabled fixes applied after the session. Save is now gated on a completed Apply with no pending edits, so it cannot flush stale device state; K95 last-applied records the colour actually sent. The device list is a native StandardListView (keyboard/arrow navigation, accessible list roles) and colour/DPI/profile controls carry accessible labels. App tests cover profile round-trip, corrupt file, undo and the worker packet sequences.
  - App-state tests (4): profile round-trip through a fresh state, missing directory defaults, corrupt file warning with file untouched, undo.
Files and symbols changed (this session):
  crates/peripheral-core/src/{sensei,k95,session,ids,codec,transport,fake,hid_report,profile,util}.rs
  crates/peripheral-host/src/{discover,hid,notify,store,hostkeymap}.rs
  crates/periferal-cli/src/{main,hw}.rs
  crates/configurator/{src/main.rs,src/worker.rs,src/bench.rs,ui/app.slint,build.rs}
  scripts/{env.sh,package-macos.sh,verify.sh}; .github/workflows/ci.yml; GAPS.md
  LICENSE, LICENSES/{GPL-3.0-only,Apache-2.0,MIT}.txt, THIRD-PARTY-NOTICES.md, RELEASE-NOTES.md
  evidence/{inventory,hardware,performance,runs}, evidence/{sources,capability-transport-table,acceptance-matrix,packaging,performance}.md
Last verified command, result, and evidence path:
  `cargo test --workspace --locked`: 70 tests (56 core + 14 host), all pass; clippy -D warnings clean; release build succeeds.
  Firmware on hardware: Sensei `24 01…` -> 1.24; K95 feature reply `000e01000001010001290303031c1b2d1b…` -> 3.41. evidence/hardware/firmware-query-macos-aarch64.json, evidence/hardware/k95-transport.md.
  Bench: 10 launches, first window median ~280 ms (243-668), physical footprint median 35.8 MiB (34.7-69.3), resident ~109 MiB, event-loop p95 ~0.018 ms, 0 idle worker commands. Five-minute idle on the AOC panel: 35.14 MiB, 952 ms CPU (0.32% of one core), 0 worker commands, +288 KiB, UI p95 0.017 ms. evidence/performance.md + runs/ + bench-idle-300s.json.
  Stability: `periferal soak --seconds 90 --threads 4` = 20,782 enumerations + 20,782 descriptor opens, 0 failures; self-check 5/5 exit 0; window placement on the AOC (`24G1WG4`) confirmed.
  Cross-target lint: `cargo clippy --workspace --all-targets --target x86_64-unknown-linux-gnu|x86_64-pc-windows-msvc -- -D warnings` on toolchain 1.98.1 passes (fake cc/ar/pkg-config, no linking).
  `cargo test -p configurator`: 8/8 tests pass (4 app-state: profile round-trip, missing dir, corrupt file untouched, undo; 4 worker with injected transport: K95 20-packet plan + exactly two exit packets on shutdown, stop does not duplicate exit, Sensei apply order, open-failure event).
  `--self-check` readout: empty config -> selected SteelSeries Sensei 310, profile "Default"; saved config -> selected SteelSeries Sensei 310, profile "Daily" (auto-selection + profile load verified headlessly).
  `scripts/verify.sh`: fmt, clippy, all tests, release build, ad-hoc bundle and codesign verification pass end to end; output refreshed in evidence/build-verification.txt.
  DPI guide: 5-pass verdict logic unit-tested (`dpi_ratio_verdict`), non-blocking reads with 1 ms cursor polling, acceleration crash backup and between-window restore; the page is open on the AOC for the owner's run.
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
Outstanding uncertainty or blocker:
  - Remaining owner-observed checks: one K95 Apply from the window, vendor services explicitly inactive, permission prompts, 50x physical attach/detach, fresh-user-profile launch, VoiceOver/keyboard navigation, sleep/wake. **No improvised physical procedures are requested from the owner any more**; these rows stay awaiting hardware.
  - DPI raw-count doubling is **not measured and not claimed**. `0x53` stages preset values; the hardware button selects the active preset. The guided page (`periferal-ui --dpi-guide`) uses fixed on-screen START/END markers, disables pointer acceleration for the measurement, records five passes per preset, uses a non-blocking HID read + 1 ms cursor polling (avoids speed-dependent overshoot at END) and decides on the ratio (~2.0/0.5) with CV shown as context rather than a perfection gate; protocol in evidence/dpi-test-protocol.md. A crash-recovery file restores pointer acceleration if the process is killed mid-measurement, and acceleration is restored between windows so the pointer feels normal while the DPI button is pressed. The verdict rules are a unit-tested pure function (ratio 1.80–2.20 or 0.45–0.55 = pass; 0.85–1.18 = no doubling; CV only labels "noisy").
  - Host remap needs a service-targeted retry (all K95 keyboard services or IOKit setProperty) before it can be released.
  - The window's Apply path for K95 was not physically exercised (CLI path and shared codecs were); verify once in the window before final release sign-off. (The CLI effect is proven.)
  - macOS host remap lifetime and TCC behaviour must be recorded on the tested OS; the first attempt had no typing effect.
  - Minimal shell is 25.61 MiB; full window 35.8 MiB median; proposed budget 40 MiB. Physical 50x attach/detach and first-launch-after-boot are not measured.
Checked this round (evidence already recorded): card 03 Requires (owner-agreed temporary colour, K95 harmless query, mode/exit identified), card 07 Persist (atomic versioned profiles, separation of portable/local state, partial/step reporting, no automatic flash retry; tests), card 08 termination (window close -> zero processes, persistence documented), card 09 Requires (release app + configure-and-quit/no-agent modes).
Release state: the app and CLI are usable now. `open "dist/Peripheral Configurator.app"`; the saved "Daily" profile (green mouse, blue keyboard) loads on selection. Hardware rows that are not ticked are recorded as awaiting hardware in GAPS.md; they are not release blockers for the released controls.
Next concrete action, expected observation, and fallback if it fails:
  1) Do not ask the owner to improvise physical movement again. Remaining rows are documented as awaiting hardware and can be revisited only with a proper fixture or when the owner chooses.
  2) Independent work: keep the evidence and release docs current, keep CI green, and leave the DPI raw-count check explicitly unmeasured.
  3) Notarization stays pending: only local signing identities exist on this Mac (SnapNote Local Signing, untrusted HandyTerminal Dev); no Developer ID.
  4) If a future hardware check fails, preserve the failing result and the last good profile; mark that capability blocked while keeping released capabilities.
