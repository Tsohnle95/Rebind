Active card / last completed card: 01 (in progress — code, inventory and CI workflow done; waiting for the first three-OS CI run)
Project paths and exact build/test commands:
  Repo: /Users/tdawg/code-repositories/periferal-ui (public: github.com/Tsohnle95/periferal-ui)
  Local (sandboxed): `source scripts/env.sh && cargo test --workspace --locked` and `cargo build --workspace --release --locked`
  CI: `.github/workflows/ci.yml`, jobs macos-14/aarch64-apple-darwin, windows-2022/x86_64-pc-windows-msvc, ubuntu-24.04/x86_64-unknown-linux-gnu; each runs fmt, clippy -D warnings, `cargo test --workspace --locked`, `cargo build --workspace --release --locked` and prints `rustc -vV`/host triple.
Accepted decisions and invariants relevant to this card:
  - Crates: peripheral-core (pure), peripheral-host (HIDAPI/OS), periferal-cli (read-only tools), configurator (Slint). No hardware/window needed for core tests.
  - `Report.payload` never contains HIDAPI's leading report-ID byte; `Report::framed()` adds it, so the zero-report-ID rule is tested separately from model payloads.
  - One physical device -> one row; roles from measured usage page/usage (Sensei vendor ffc0:0001 iface 0; K95 vendor ffc2:0004 iface 1); ambiguous/missing vendor collection => read-only.
  - Evidence never contains serials or host paths: serial is reduced to a non-reversible FNV token, path is `serde(skip)`.
  - Slint: GPLv3 option, `configurator` crate is GPL-3.0-only; other crates MIT OR Apache-2.0 (see evidence/sources.md).
  - hidapi 2.6.7 with `macos-shared-device`; Linux static hidraw; Windows HID backend.
Platform milestone / OS build / target triple / UI renderer: macOS 27.0.1 (26A434) arm64, aarch64-apple-darwin, Slint 1.19.1 Winit + software renderer
Device / VID:PID / transport / firmware / HID backend: both attached; Sensei 310 1038:1722 (vendor iface 0, 64B in/out, 262B feature, unnumbered); K95 Platinum 1b1c:1b2d (vendor iface 1, unnumbered 64B in/out/feature); HIDAPI 2.6.7. Firmware not yet re-confirmed with our transport (research read-only query: Sensei raw 24 01 = BCD 1.24; K95 reply reports 0x0308 = 3.08).
Feature state: planned | fixture passed | hardware pending | hardware passed | blocked
  - Discovery/classification: fixture passed (44 hardware-free tests, incl. captured Mac fixture). Hardware: rows observed in `periferal inventory --probe`.
  - Device codecs: planned (card 03/04).
  - UI: builds and launches (window shown); no writes yet.
Files and symbols changed:
  Workspace Cargo.toml/Cargo.lock, rust-toolchain.toml; crates/peripheral-core/src/{lib,ids,codec,transport,fake,hid_report,profile,util}.rs;
  crates/peripheral-host/src/{lib,discover,hid,store}.rs; crates/periferal-cli/src/main.rs;
  crates/configurator/{build.rs,src/main.rs,ui/app.slint}; evidence/inventory/*; evidence/sources.md; .github/workflows/ci.yml; README.md.
Last verified command, result, and evidence path:
  `cargo test --workspace --locked` (local): 44 tests passed. `cargo build --workspace --release --locked`: success. `cargo clippy --workspace --all-targets -- -D warnings`: clean.
  `./target/debug/periferal inventory --probe --evidence evidence/inventory` => 2 device rows, 5 collections for the mouse (pointer/keyboard/2 consumer/vendor), 7 for the keyboard (keyboard + 5 sibling top-level collections on iface 0, vendor ffc2:0004 on iface 1), all opened read-only; evidence/inventory/{collections,inventory}-macos-aarch64.json + descriptors/.
Physical result and recovery/restore status:
  No permanent change made by this session. Research probing sent one volatile Sensei DPI preset-1 write (value 0x07 = 800 DPI, the profile default; no 0x59 save), so it reverts on unplug/power cycle; nothing was flashed. Firmware queries were read-only.
Outstanding uncertainty or blocker:
  - First three-OS CI run not yet observed (workflow just pushed). Windows/Linux runners have no devices: inventory smoke test is macOS-only.
  - K95 vendor collection has both an output report and feature reports; which pipe actually accepts our writes is card 03's risk.
  - Sensei lighting needs a physical observation (owner) to claim "hardware passed"; a silent no-op looks like success (no acks).
Next concrete action, expected observation, and fallback if it fails:
  Push, watch the three CI jobs go green (build+fixtures on macOS/Windows/Linux), tick card 01, then implement card 02 (native IOKit matching/removal notifications, one-writer session with bounded queue/generation checks, diagnostics in the window and `periferal diagnose`).
  Expected: three green jobs with the same 44 tests; the Mac smoke test prints the two device rows. If a runner fails on a missing system library, add only that package to the Linux step (or feature) and rerun; do not weaken the test suite.
