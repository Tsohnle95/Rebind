# Capability and transport table

Measured with `periferal inventory --probe` on macOS 27.0.1 (26A434), arm64.
All reports on both control collections are unnumbered (report ID 0); HIDAPI
buffers therefore carry a leading `00` that is *not* part of the model payload.

| | SteelSeries Sensei 310 | Corsair K95 RGB Platinum |
|---|---|---|
| USB ID | `1038:1722` | `1b1c:1b2d` |
| Serial exposed | yes (hashed in evidence) | yes (hashed in evidence) |
| Control collection | usage `ffc0:0001`, interface 0 | usage `ffc2:0004`, interface 1 |
| Input reports | 64 B (id 0) | 64 B (id 0) |
| Output reports | 64 B (id 0) | 64 B (id 0) |
| Feature reports | 262 B (id 0) | 64 B (id 0) |
| Other collections | pointer `0001:0002` (if 1), keyboard `0001:0006` (if 2), consumer `000c:0001` | keyboard `0001:0006` plus five sibling top-level collections on iface 0 sharing a 192-byte descriptor |
| Firmware measured | 1.24 (BCD 0x0124, matches `bcdDevice`) | 3.41 (`0x0329`), bootloader `0x0303` |
| Firmware query | output `90 00`; reply on the 64-byte input pipe | output `0e 01 00 00`; reply latched in the 64-byte feature report |
| Lighting | FEATURE `5b 00 …`, 35 payload bytes for a static colour | OUTPUT, 12 × 64-byte packets after software-mode entry |
| DPI | OUTPUT `53 00 <preset> <value> 00 42` | not applicable |
| Buttons | OUTPUT `31 00` + 8 × 5-byte fields | no hardware remap on this PID |
| Save | OUTPUT `59 00` flushes staged state to flash | no safe path: `0x14` write has no documented read-back/backup; not implemented |
| Mode handling | none needed | enter: `07 04 02`, routing table, `07 05 02 00 03 00`; exit: `07 04 01` twice |

## Evidence class per capability

| Capability | Fixture | USB transfer | Physically observed |
|---|---|---|---|
| Sensei firmware query | passed | passed (`2401…`) | read-only, no visible effect |
| Sensei DPI presets | passed | transfer accepted (volatile 800 write during research) | pending owner check |
| Sensei logo/wheel RGB | passed | not yet sent by this app | pending owner check |
| Sensei buttons | passed | not yet sent | pending owner check |
| Sensei save | passed (bytes) | not sent | pending owner decision (writes flash) |
| K95 firmware query | passed | passed (`000e01…`) | read-only |
| K95 static RGB | passed (20-packet plan) | not yet sent | pending owner check |
| K95 mode exit | passed (bytes) | not yet sent | pending owner check |
| K95 onboard save | absent by design | — | blocked (no safe documented path) |
| K95 hardware key remap | absent upstream | — | blocked (host remap only, card 05) |

## HID descriptor facts behind the table

```
Sensei vendor (75 hex chars):
06 c0 ff 09 01 a1 01 06 c1 ff 15 00 26 ff 00 75 08
09 f0 95 40 81 02   ; input  64 B
09 f1 95 40 91 02   ; output 64 B
09 f2 96 06 01 b1 02; feature 262 B
c0

K95 vendor (56 hex chars):
06 c2 ff 09 04 a1 01 15 00 26 ff 00 95 40 75 08
09 02 b1 02         ; feature 64 B
09 02 81 02         ; input   64 B
09 04 91 02         ; output  64 B
c0
```
