# Sources, pinned revisions and license obligations

All protocol knowledge below was read from the pinned revisions on 2026-11-30.
No upstream source code, table text or fixture was copied into this project:
the Rust encoders are an independent reimplementation of the wire format, and
every report is checked against golden fixtures derived from the references and
from what the attached hardware actually accepts.

## Protocol references

| Project | Pinned revision | License | What this project uses it for | Obligation |
|---|---|---|---|---|
| [rivalcfg](https://github.com/flozz/rivalcfg) | `189ff05f4022d58b9bac5cf388ad4a4b4892fc7f` (2026-11-16) | WTFPL (per the repository LICENSE file) | Sensei 310 model settings: report types, commands, DPI encoding, button table layout, save and firmware-query commands | None beyond keeping this attribution. We reimplemented the byte layout; no Python code is vendored. |
| [ckb-next](https://github.com/ckb-next/ckb-next) | `e22eaf2fba7f93764b4c6d4413bb83eeca75d10a` (2026-10-21) | GPL-2.0 | K95 Platinum framing (64-byte packets, commands 0x07/0x0e/0x7f), firmware query, software-mode entry/exit, colour packet layout, save behaviour | GPL-2.0 code is **not** copied. Only protocol facts are reimplemented. If code were ever copied, this project's distribution licence would have to change. |
| [corsair-protocol](https://github.com/ckb-next/corsair-protocol) | `d628c914e4f825a32ef209b5c308146e28bd0378` (2020-03-13) | No LICENSE file; README states CC BY-SA 4.0 | Command/response framing overview and the Platinum interrupt-transfer warning | Attribution recorded here. Prose is not reproduced. |

Local research notes (not shipped) were captured in `.research/` during
investigation and are gitignored.

## Rust dependencies

| Crate | Version | License | Use |
|---|---|---|---|
| `hidapi` | 2.6.7 (and bundled C hidapi submodule) | MIT | HID enumeration, feature/output reports, shared-mode open on macOS |
| `slint` | 1.19.1 | GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0 | Single compiled desktop window (Winit backend, software renderer) |
| `serde`, `serde_json` | 1.0.229 / 1.0.154 | MIT OR Apache-2.0 | Profiles and evidence serialization |
| `thiserror` | 2.0.21 | MIT OR Apache-2.0 | Error types |
| `log` | 0.4.35 | MIT OR Apache-2.0 | Diagnostics logging |

All versions are pinned in `Cargo.lock`, which CI consumes with `--locked`.

## Slint licence decision

The `configurator` crate (the only crate linking Slint) is licensed
`GPL-3.0-only`, exercising Slint's GPLv3 option. The source of this repository
is public, which satisfies GPLv3's source-availability obligation for the
distributed binary. The crate's own code remains available under the same
terms. The pure crates (`peripheral-core`, `peripheral-host`,
`periferal-cli`) stay `MIT OR Apache-2.0`.

Slint's pricing page (checked 2026-11-30) lists a paid royalty-free option for
proprietary desktop applications; attribution to Slint is optional there. If
the owner later wants a proprietary distributed build, that paid option (or a
commercial licence) must replace the GPLv3 choice before distribution. This is
recorded as an open distribution decision, not a technical blocker.

## Hardware baseline

| Fact | Value | How measured |
|---|---|---|
| Host OS | macOS 27.0.1 (26A434), arm64 (Apple Silicon) | `sw_vers`, `uname -m` |
| Toolchain | rustc 1.98.1 (48a229cea 2026-09-01), cargo 1.98.1 | `rustc -vV`, `cargo -V` |
| Sensii 310 USB ID | `1038:1722` | `hidutil list`, HIDAPI enumeration |
| Sensei 310 collections (macOS) | pointer `0001:0002` (if 1, 9-byte input), keyboard `0001:0006` (if 2, 8/4-byte inputs), vendor `ffc0:0001` (if 0, 64-byte in/out, 262-byte feature) | `periferal inventory --probe` |
| K95 Platinum USB ID | `1b1c:1b2d` | `hidutil list`, HIDAPI enumeration |
| K95 collections (macOS) | keyboard `0001:0006` and five sibling top-level collections on interface 0 sharing a 192-byte descriptor; vendor `ffc2:0004` (if 1, unnumbered 64-byte in/out/feature) | `periferal inventory --probe` |
| K95 vendor descriptor | `06c2ff0904a101150026ff00954075080902b1020902810209049102c0` | captured read-only, `evidence/inventory/descriptors/` |
| Sensei vendor descriptor | `06c0ff0901a10106c1ff150026ff00750809f09540810209f19540910209f2960601b102c0` | captured read-only |
| Sensei firmware | 1.24 (reply bytes `24 01`, BCD `0x0124`, matches the USB `bcdDevice`) | read-only `0x90 00` query over the output pipe; answer on the 64-byte input pipe |
| K95 firmware | 3.41 (`0x0329`), bootloader `0x0303`, layout ANSI, poll-rate code 1 ms | read-only `0e 01 00 00` query on the vendor collection; reply latched in the 64-byte feature report |
| K95 transport | HIDAPI output write reaches the board; 3/3 identical identity replies via the feature report; interrupt IN stayed silent for 4 s | `periferal k95-debug`, recorded in `evidence/hardware/k95-transport.md` |
