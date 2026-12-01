Active card / last completed card: 03 (in progress: both firmware queries pass; visible colour checks need the owner) — card 01 complete, card 02 pass box awaiting a physical replug
Project paths and exact build/test commands:
  Repo: /Users/tdawg/code-repositories/periferal-ui (github.com/Tsohnle95/periferal-ui)
  Local sandbox: `source scripts/env.sh && cargo test --workspace --locked` / `cargo build --workspace --release --locked` / `cargo clippy --workspace --all-targets -- -D warnings`
  Hardware: `cargo run -p periferal-cli -- inventory --probe` · `... -- fw` · `... -- sensei-logo --color '#00ff00' --hold 20 --yes` · `... -- k95-color --color '#0000ff' --hold 20 --yes`
  CI: `.github/workflows/ci.yml`; last run 46566629729 (commit a1a3ad5) green on macos-26/aarch64-apple-darwin, windows-2022/x86_64-pc-windows-msvc, ubuntu-24.04/x86_64-unknown-linux-gnu.
Accepted decisions and invariants relevant to this card:
  - `Report.payload` excludes HIDAPI's leading report-ID byte; fixtures assert both payload and framed bytes.
  - One physical device -> one row; control collection by measured usage (Sensei ffc0:0001 if0, K95 ffc2:0004 if1); ambiguous/missing vendor collection => read-only.
  - Session: one writer, generation-fenced, bounded queue, coalesced previews, FIFO Apply/Save, 8 unit tests.
  - No persistent writes without a safe, documented path: K95 onboard save is not implemented; Sensei save (0x59) exists in the codec but has not been sent.
  - Slint GPLv3 option; `configurator` = GPL-3.0-only, other crates MIT/Apache-2.0.
Platform milestone / OS build / target triple / UI renderer: macOS 27.0.1 (26A434) arm64, aarch64-apple-darwin, Slint 1.19.1 Winit + software renderer
Device / VID:PID / transport / firmware / HID backend:
  Sensei 310 1038:1722, vendor iface 0 (OUT 64, FEATURE 262, IN 64, unnumbered), firmware 1.24 (BCD 0x0124), HIDAPI 2.6.7 shared open. Firmware query answers on the input pipe.
  K95 Platinum 1b1c:1b2d, vendor iface 1 (OUT/FEATURE/IN 64, unnumbered), firmware 3.41 (0x0329, bootloader 0x0303), HIDAPI 2.6.7. Output write reaches the board; the identity reply is latched in the FEATURE report (3/3 identical), the input pipe stayed silent for 4 s.
Feature state: planned | fixture passed | hardware pending | hardware passed | blocked
  - Inventory/classification, row grouping, descriptors: fixture passed + real hardware observed.
  - Sensei lighting/DPI/buttons/save codecs: fixture passed. USB transfer: firmware query hardware passed; colour/buttons writes not yet sent by this app.
  - K95 firmware query: fixture passed + hardware passed (read-only). K95 static colour: fixture passed; USB transfer not yet attempted (needs owner).
  - K95 key remap: blocked (no hardware remap on this PID; host-only path is card 05).
  - K95 onboard save: blocked (no safe documented save/read-back); not offered.
Files and symbols changed:
  crates/peripheral-core/src/{sensei,k95,session,ids,transport,fake,hid_report,profile}.rs
  crates/peripheral-host/src/{discover,hid,notify,store}.rs
  crates/periferal-cli/src/{main,hw}.rs
  crates/configurator/{src/main.rs,ui/app.slint}
  evidence/inventory/*, evidence/hardware/{firmware-query-macos-aarch64.json,k95-transport.md}, evidence/capability-transport-table.md, evidence/sources.md
Last verified command, result, and evidence path:
  `cargo test --workspace --locked`: 68 tests (54 core + 14 host), all passing. `cargo clippy --workspace --all-targets -- -D warnings`: clean.
  `periferal fw` on hardware: Sensei read `24 01…` → 1.24; K95 feature read `00 0e01000001010001290303031c1b2d1b…` → 3.41, id 1b1c:1b2d, ANSI, 1 ms poll. Evidence: evidence/hardware/firmware-query-macos-aarch64.json, evidence/hardware/k95-transport.md.
  CI run 46566629729: all three OS jobs success (fmt, clippy, tests, release build, macOS inventory smoke test).
Physical result and recovery/restore status:
  No persistent change made by this session. Research probes (earlier) sent one volatile Sensei DPI preset-1 = 800 DPI write with no save. The K95 has only received read-only identity queries; it has never been put into software lighting mode by this app.
  Restore rules: Sensei colour/DPI without 0x59 revert on replug; K95 software mode exits with `k95-leave` or replug if the process is killed.
Outstanding uncertainty or blocker:
  - Owner-observed checks: Sensei logo colour, K95 static colour + typing during software mode, unplug/replug row refresh, and permission-denial behaviour. Exact commands are in the Next action block.
  - Whether the K95 acts on mode/colour output packets (transport proven, effect not).
  - Card 05 macOS host-only key remap (hidutil/TN2450) is unimplemented; the UI does not offer bindings yet.
Next concrete action, expected observation, and fallback if it fails:
  1) Ask the owner to run the two visible checks while watching the devices:
     a. Sensei: `cargo run -p periferal-cli -- sensei-logo --color '#00ff00' --hold 20 --yes`
        Expected: logo turns solid green within ~1 s, pointer/clicking unaffected; after 20 s the tool prints that nothing was saved. Restore: unplug/replug the mouse; if it stays green, rerun with the previous colour via `--color`.
     b. K95: `cargo run -p periferal-cli -- k95-color --color '#0000ff' --hold 20 --yes`
        Expected: all keys blue, ordinary typing works, then onboard lighting returns after the automatic exit sequence. Restore if interrupted: `cargo run -p periferal-cli -- k95-leave --yes`, or unplug/replug.
     c. While the app is open, unplug/replug each device; expect the row to disappear/reappear without affecting typing/clicking.
  2) If (a) or (b) shows no effect, keep the transport result, record the failure, and fall back to read-only features plus the Sensei save-free controls; do not claim the feature.
  3) Continue independent work: card 04 Sensei DPI/lighting apply flow, card 05 host-only remap investigation, card 07 Slint controls and profiles.
