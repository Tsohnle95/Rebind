# Rebind

**Rebind** is the new name for the app previously released as Peripheral Configurator. The Cargo crates, the `periferal-ui` build target, the `periferal` CLI and the bundle identifier are unchanged.

A small compiled desktop app for configuring wired Corsair and SteelSeries
peripherals without iCUE or SteelSeries Engine/GG. One Slint window; stable
Rust core; device protocols implemented from published protocol references and
verified against the attached hardware.

Initial release target: **macOS on Apple Silicon**. The same workspace builds
and runs its hardware-free test suite on macOS, Windows and Linux in CI; the
Windows and Linux hardware releases are later milestones.

## Status

Release notes are in [RELEASE-NOTES.md](RELEASE-NOTES.md); the living checkpoint
is [STATUS.md](STATUS.md); the plan is [IMPLEMENTATION-PLAN.md](IMPLEMENTATION-PLAN.md);
the concise release gap list is [GAPS.md](GAPS.md). Evidence lives in
[evidence/](evidence/), with source pins and licence obligations in
[evidence/sources.md](evidence/sources.md), the capability/transport table in
[evidence/capability-transport-table.md](evidence/capability-transport-table.md)
and the release matrix in [evidence/acceptance-matrix.md](evidence/acceptance-matrix.md).

What the window offers today:

| Device | Controls | Physical status |
|---|---|---|
| SteelSeries Sensei 310 (`1038:1722`) | logo + wheel colour, DPI presets 1/2, preview, apply, undo, explicit Save to device, profile save/load | released; owner-observed colour/DPI toggle |
| Corsair K95 RGB Platinum (`1b1c:1b2d`) | static whole-keyboard colour, stop lighting, profile save/load | codec and identity query tested; owner-observed lighting check pending |

Deliberately **not** offered: K95 onboard save (no documented, restorable
format), K95 hardware key remapping (the firmware has no key→key field), G-key
bindings, per-key lighting/LightEdge zones, and Sensei button remapping in the
window (the full eight-button codec exists and is fixture-tested but its physical
check is pending). The CLI can apply a button map for that check.

K95 software lighting is host-owned RAM state: it is shown only while the app
runs, and the app sends the three-packet documented exit sequence when it quits
or when STOP LIGHTING is pressed. A SIGKILL, a crash before the exit is written,
or a refused exit write can leave the keyboard in software lighting; replug it
or run `periferal k95-leave --yes` (the window's lighting panel says the same).
The exit sequence is 20 apply packets plus three exit packets: `07 05 01` to
restore onboard lighting, then two `07 04 01` routing packets.

Set `PERIFERAL_K95_DEBUG=1` before launching to log every changed key identity
to `/tmp/periferal-k95-keys.log` and stderr. That log is how the keyboard's own
lighting key was identified as `0x03` bit 71; without the variable the release
path does no per-key synchronous file I/O. Brightness-write timing lines are
always logged.

## Build and test

```sh
cargo test --workspace --locked          # hardware-free fixtures, all OSes
cargo build --workspace --release --locked
cargo run -p configurator                # the window
./target/release/periferal inventory --probe   # read-only diagnostics
./scripts/package-macos.sh               # dist/Rebind.app
HARDENED=1 ZIP=1 ./scripts/package-macos.sh   # hardened-runtime flag + zip
./scripts/verify.sh                      # fmt + clippy + tests + build + bundle
```

Toolchain: Rust 1.98.1 (`rust-toolchain.toml`); dependencies pinned in
`Cargo.lock`. Native dependencies: none beyond the C hidapi bundled by the
`hidapi` crate (built with `cc`). Linux uses the static hidraw backend, Windows
the HIDAPI HID backend, and macOS opens shared (non-seizing) devices.

In this sandboxed development environment `~/.cargo` and `~/.rustup` are not
writable, so `source scripts/env.sh` selects the installed stable toolchain and
caches crates inside `.cargo-home/`. CI and normal machines do not need it.

## Command-line tools

| Command | What it does |
|---|---|
| `periferal inventory [--probe] [--evidence dir]` | read-only HID inventory; `--probe` opens each collection in shared mode and reads its report descriptor |
| `periferal fw` | read-only firmware/identity queries for both devices |
| `periferal sensei-apply --logo '#00ff00' --wheel '#0000ff' --dpi1 800 --dpi2 1600 [--save] [--yes]` | ordered DPI + lighting transaction; Save is separate and writes flash |
| `periferal sensei-logo --color '#00ff00' --hold 20 [--then '#ff0000'] [--yes]` | temporary logo colour with replug/`--then` restore |
| `periferal sensei-button --index 5 --keyboard 0x68 [--save] [--yes]` | full eight-button map with one change |
| `periferal sensei-settings [--json]` | read-only `0x92` readback: active DPI preset and both stored DPI values |
| `periferal sensei-dpi-set --dpi-value <n> [--save] [--yes]` | write the active preset and verify the exact value by readback |
| `periferal k95-color --color '#0000ff' --hold 20 [--yes]` | enter software lighting mode, show a colour, then always send the exit sequence |
| `periferal k95-leave [--yes]` | send the exit sequence after an interrupted test |
| `periferal k95-keymap --list \| --set <src> <dst> \| --restore [--yes]` | macOS host-only key remap via the documented `UserKeyMapping` service property; only this app's entries are removed |
| `periferal k95-debug` | transport experiment for the vendor collection (read-only identity query) |

Every write requires `--yes`; `--dry-run` prints the exact bytes and sends
nothing.

## Measurement

`periferal-ui --bench-json <file> --bench-idle-seconds <s>` writes an on-machine
measurement (first usable window, physical footprint, event-loop latency,
simulated sessions, idle CPU/worker commands) and exits. `--self-check` opens,
applies inventory, joins the device worker and exits 0. Automated runs and
`--place-on-aoc` put the window on the AOC panel (`24G1WG4`) so they do not take
over the main display; `--list-displays` prints the display names, origins and
sizes without opening a window.

## Privacy and evidence rules

Evidence and profiles never contain serial numbers, typed input or host-local
HID paths. Inventory files keep only a non-reversible identity token. Host-only
keymaps and existing device profiles stay local.

## Licence

`peripheral-core`, `peripheral-host` and `periferal-cli` are MIT OR
Apache-2.0. The `configurator` binary links Slint under its GPLv3 option and is
therefore GPL-3.0-only; see [LICENSE](LICENSE),
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) and
[evidence/sources.md](evidence/sources.md) for the licence texts, attribution
and the obligations of the protocol references. The bundle carries these files
in `Contents/Resources`.
