Active card / last completed card: 10 (in progress; cards 01 complete, 02-03 waiting on physical checks, 04-10 code/evidence in place)
Project paths and exact build/test commands:
  Repo: /Users/tdawg/code-repositories/periferal-ui (github.com/Tsohnle95/periferal-ui)
  Build/test (sandbox): `source scripts/env.sh && cargo test --workspace --locked` and `cargo build --workspace --release --locked`
  Lint: `cargo clippy --workspace --all-targets -- -D warnings` (clean). Package: `./scripts/package-macos.sh`.
  Window: `cargo run -p configurator`; headless checks: `./target/release/periferal-ui --self-check`, `--bench-json <file> --bench-idle-seconds <s>`.
  Hardware CLI: `periferal inventory --probe`, `fw`, `sensei-apply`, `sensei-logo`, `sensei-button`, `k95-color`, `k95-leave`, `k95-keymap`, `k95-debug`.
  CI: `.github/workflows/ci.yml`; run 46566629729 (commit a1a3ad5) green on macos-26/aarch64, windows-2022/x86_64, ubuntu-24.04/x86_64 (fmt, clippy, tests, release build).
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
  - Inventory/discovery/descriptors: fixture + real hardware observed; unplug/replug refresh pending owner.
  - Sensei firmware query: fixture + hardware passed. Sensei lighting/DPI/buttons/save: fixture passed; lighting/DPI writes not yet accepted by a physical observation. Save not sent (flash).
  - K95 firmware query: fixture + hardware passed. K95 static colour + mode exit: fixture passed; USB transfer + physical pending owner.
  - K95 hardware remap: blocked (absent in firmware). Host-only remap: implemented + merge/restore tests; not applied/physical.
  - G-keys, per-key/LightEdge, K95 onboard save: unavailable/blocked by design.
  - UI/profiles: implemented (worker, profiles, partial-step reporting, corruption-tolerant load); physical acceptance pending.
Files and symbols changed (this session):
  crates/peripheral-core/src/{sensei,k95,session,ids,codec,transport,fake,hid_report,profile,util}.rs
  crates/peripheral-host/src/{discover,hid,notify,store,hostkeymap}.rs
  crates/periferal-cli/src/{main,hw}.rs
  crates/configurator/{src/main.rs,src/worker.rs,src/bench.rs,ui/app.slint,build.rs}
  scripts/{env.sh,package-macos.sh}; .github/workflows/ci.yml
  evidence/{inventory,hardware,performance,runs}, evidence/{sources,capability-transport-table,acceptance-matrix,packaging,performance}.md
Last verified command, result, and evidence path:
  `cargo test --workspace --locked`: 70 tests (56 core + 14 host), all pass; clippy -D warnings clean; release build succeeds.
  Firmware on hardware: Sensei `24 01…` -> 1.24; K95 feature reply `000e01000001010001290303031c1b2d1b…` -> 3.41. evidence/hardware/firmware-query-macos-aarch64.json, evidence/hardware/k95-transport.md.
  Bench: 10 launches, first window median ~280 ms (243-668), physical footprint median 35.8 MiB (34.7-69.3), resident ~109 MiB, event-loop p95 ~0.018 ms, 0 idle worker commands. Five-minute idle on the AOC panel: 35.14 MiB, 952 ms CPU (0.32% of one core), 0 worker commands, +288 KiB, UI p95 0.017 ms. evidence/performance.md + runs/ + bench-idle-300s.json.
  Stability: `periferal soak --seconds 90 --threads 4` = 20,782 enumerations + 20,782 descriptor opens, 0 failures; self-check 5/5 exit 0; window placement on the AOC (`24G1WG4`) confirmed.
  Package: `codesign --verify` valid; identifier dev.periferal.configurator; bundle self-check exit 0. evidence/packaging.md.
Physical result and recovery/restore status:
  No persistent change made. No Sensei colour/button write and no K95 mode entry has been performed by this app yet; only read-only firmware queries and inventory/descriptor reads. Earlier research wrote one volatile Sensei DPI preset-1=800 (no Save), reverted by replug.
  Restore rules: Sensei colour/DPI/buttons without `59` revert on replug; K95 software mode exits with `k95-leave` or replug if killed.
Outstanding uncertainty or blocker:
  - Owner-observed checks for every released control (matrix rows marked pending): Sensei logo/wheel/DPI, K95 static colour + typing, button map, unplug/replug rows, vendor apps closed, permission prompts.
  - Whether the K95 acts on the 20-packet software-mode/colour plan (transport proven, effect not).
  - macOS host remap lifetime (reconnect/logout) and TCC behaviour must be recorded on the tested OS.
  - Minimal Slint window baseline for the footprint budget is not measured (full-window median is 35.8 MiB; budget proposed at 45 MiB).
  - Physical 50x attach/detach batch and first-launch-after-boot are not measured.
Next concrete action, expected observation, and fallback if it fails:
  1) Measurement work for this session is recorded; remaining measurement gaps are the minimal-window baseline and physical reconnect/boot batches.
  2) Ask the owner to run, in a blank document with iCUE/GG quit:
     a. `periferal sensei-logo --color '#00ff00' --hold 20 --yes` -> logo turns green, pointer works; restore by unplug/replug (or `--then` with the prior colour).
     b. `periferal sensei-apply --logo '#00ff00' --wheel '#0000ff' --dpi1 800 --dpi2 1600 --yes` -> both zones differ, DPI toggle changes speed.
     c. `periferal k95-color --color '#0000ff' --hold 20 --yes` -> all keys blue, typing works, onboard lighting returns after the automatic exit.
     d. While the app is open, unplug/replug each device -> rows disappear/reappear, input never stops.
  3) Record each observation in evidence/acceptance-matrix.md and STATUS.md; only then tick the card 03/04/06/07 pass boxes.
  4) If a colour has no visible effect, keep the transport evidence, mark the feature blocked, and leave the read-only/other capabilities released.
