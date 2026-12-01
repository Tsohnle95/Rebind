# Peripheral Configurator

A small compiled desktop app for configuring wired Corsair and SteelSeries
peripherals without iCUE or SteelSeries Engine/GG. One Slint window; stable
Rust core; device protocols implemented from published protocol references and
verified against the attached hardware.

Initial release target: **macOS on Apple Silicon**. The same workspace builds
and runs its hardware-free test suite on macOS, Windows and Linux in CI; the
Windows and Linux hardware releases are later milestones.

## Status

The living checkpoint is [STATUS.md](STATUS.md); the plan is
[IMPLEMENTATION-PLAN.md](IMPLEMENTATION-PLAN.md). Evidence lives in
[evidence/](evidence/), with source pins and licence obligations in
[evidence/sources.md](evidence/sources.md).

Supported hardware (claimed only once physically verified):

| Device | USB ID | Features |
|---|---|---|
| SteelSeries Sensei 310 | `1038:1722` | logo + wheel RGB, two DPI presets, eight-button remap, save |
| Corsair K95 RGB Platinum | `1b1c:1b2d` | static whole-keyboard RGB |

## Build and test

```sh
cargo test --workspace --locked        # hardware-free fixtures, all OSes
cargo build --workspace --release --locked
cargo run -p configurator              # the window
./target/release/periferal inventory --probe   # read-only diagnostics
```

Toolchain: stable Rust 1.98.1 (`rust-toolchain.toml`); dependencies pinned in
`Cargo.lock`. Native dependencies: none beyond the C hidapi bundled by the
`hidapi` crate (built with `cc`); Linux uses the static hidraw backend, Windows
uses the HIDAPI HID backend, macOS opens shared (non-seizing) devices.

In this sandboxed development environment `~/.cargo` and `~/.rustup` are not
writable, so `source scripts/env.sh` selects the installed stable toolchain and
caches crates inside `.cargo-home/`. CI and normal machines do not need it.

## Layout

```
crates/peripheral-core   pure: ids/capabilities, HID descriptor parser,
                         Sensei/K95 codecs, transport trait + fake, profiles
crates/peripheral-host   HIDAPI enumeration/transport, device notifications,
                         one-writer session, per-user profile storage
crates/periferal-cli     read-only inventory/diagnostics and hardware probes
crates/configurator      Slint window (Winit backend, software renderer)
evidence/                sanitized inventory, descriptors, measurements
```

## Privacy and evidence rules

Evidence and profiles never contain serial numbers, typed input or host-local
HID paths. Inventory files keep only a non-reversible identity token. Host-only
keymaps and existing device profiles stay local.

## Licence

`peripheral-core`, `peripheral-host` and `periferal-cli` are MIT OR
Apache-2.0. The `configurator` binary links Slint under its GPLv3 option and is
therefore GPL-3.0-only; see [evidence/sources.md](evidence/sources.md) for the
recorded licence decision and the obligations of the protocol references.
