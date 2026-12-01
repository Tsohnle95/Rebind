# macOS packaging and signing (card 10)

Built with `scripts/package-macos.sh` from `target/release/periferal-ui`
(v0.1.0, arm64, rustc 1.98.1).

## Bundle

| Property | Value |
|---|---|
| Path | `dist/Peripheral Configurator.app` |
| Bundle identifier | `dev.periferal.configurator` |
| Executable | `Contents/MacOS/periferal-ui` |
| Format | app bundle, Mach-O thin (arm64) |
| Minimum macOS | 14.0 (built and tested on macOS 27.0.1, 26A434) |
| Signature (local) | ad-hoc (`codesign --sign -`) |
| Signature identifier | `dev.periferal.configurator` |
| Hardened runtime | Tested with `HARDENED=1`: `flags=0x10002(adhoc,runtime)`; app launches, inventories both devices and exits 0 |
| Notarization | Not performed; `spctl --assess` reports **rejected** (expected for ad-hoc/notarized-less builds) |
| Bundle size | 12 MB; optional zip 6.1 MB (`ZIP=1`) |
| Licence resources | `LICENSE`, `THIRD-PARTY-NOTICES.md`, `LICENSES/{GPL-3.0-only,Apache-2.0,MIT}.txt` inside `Contents/Resources` |

`codesign --verify --verbose=2` reports "valid on disk" and "satisfies its
Designated Requirement". The bundle's executable ran from inside the bundle
with `--self-check`: window created on the AOC display, inventory applied,
device worker joined, exit code 0. The same check passes with the hardened
runtime flag enabled (`HARDENED=1`), so the runtime option itself does not
break HIDAPI or the WindowServer path; notarization is still what Gatekeeper
wants.

## Permissions

The app opens HID collections in shared mode (`macos-shared-device`), never
seizes a device, uses IOKit `IOUSBHostDevice` matching for attach/detach (no
Input Monitoring prompt), and does not install an event tap or a helper. No
TCC permission was requested or needed for inventory, descriptor reads, firmware
queries, or the Sensei lighting/DPI transfers. The optional macOS host-only key
remap uses `hidutil` on the exact keyboard service and would be the only feature
that might interact with TCC; it is not offered in the UI yet.

## External distribution (pending)

A Developer ID Application identity is not available in this environment, so
the external-distribution path is not exercised. Before distributing outside
this Mac:

1. `codesign --force --options runtime --sign "Developer ID Application: ..." "dist/Peripheral Configurator.app"`
2. `xcrun notarytool submit ... --wait` with an app-specific password/profile.
3. `xcrun stapler staple "dist/Peripheral Configurator.app"` and verify with
   `spctl --assess --type execute --verbose`.
4. Re-run the acceptance matrix from a fresh user profile on a clean Mac.

These are recorded as pending, not passed.
