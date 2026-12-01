# Third-party notices

Peripheral Configurator 0.1.0. This file is copied into the app bundle's
Resources as `THIRD-PARTY-NOTICES.md`.

## Slint (GUI toolkit)

Copyright © SixtyFPS GmbH. Slint 1.19.1 is available under GPLv3, a
royalty-free desktop/mobile licence, or a commercial licence. The configurator
binary exercises the **GPLv3** option and is therefore distributed as
GPL-3.0-only. Built with Slint.

## HIDAPI

`hidapi` 2.6.7 (Rust wrapper) and the bundled C HIDAPI library are MIT
licensed. Copyright Alan Ott, Signal 11 Software, and contributors.
<https://github.com/libusb/hidapi>

## Rust dependencies

Versions are pinned in `Cargo.lock`. The direct dependencies and their licences:

| Crate | Licence |
|---|---|
| serde, serde_json | MIT OR Apache-2.0 |
| thiserror | MIT OR Apache-2.0 |
| log | MIT OR Apache-2.0 |
| libc | MIT OR Apache-2.0 |
| core-foundation, core-foundation-sys | MIT OR Apache-2.0 |
| objc2, objc2-foundation, objc2-app-kit | MIT OR Apache-2.0 |
| Slint and its transitive Windows/Linux/macOS dependencies (winit, softbuffer, accesskit, fontdb, resvg, …) | MIT OR Apache-2.0 (see upstream crates in `Cargo.lock`) |

## Protocol references

The device code is an independent reimplementation of published wire formats;
no upstream source code was copied.

* **rivalcfg** (SteelSeries Sensei 310 model definitions) — WTFPL v2,
  <https://github.com/flozz/rivalcfg>. Revision
  `189ff05f4022d58b9bac5cf388ad4a4b4892fc7f`.
* **ckb-next** (Corsair K95 Platinum protocol facts) — GPL-2.0,
  <https://github.com/ckb-next/ckb-next>. Revision
  `e22eaf2fba7f93764b4c6d4413bb83eeca75d10a`. Only protocol facts were used;
  no GPL code is linked or copied.
* **ckb-next/corsair-protocol** (framing notes) — README states CC BY-SA 4.0,
  no separate licence file, <https://github.com/ckb-next/corsair-protocol>.
  Revision `d628c914e4f825a32ef209b5c308146e28bd0378`.

See `evidence/sources.md` for the full source and licence record.
