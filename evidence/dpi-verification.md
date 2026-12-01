# DPI verification by device readback (2026-12-01)

Hand-motion raw-count procedures were removed. DPI is now set and verified
using the device's own settings block.

## Protocol

`libratbag` (`src/driver-steelseries.c`, `steelseries_read_settings`) documents a
`0x92` query whose 64-byte reply contains:

* byte 1: active resolution + 1
* byte 2: DPI code for preset 1 (`dpi = 100 * (1 + code)`)
* byte 4: DPI code for preset 2

`0x53 0x00 <preset> <code> 0x00 0x42` writes a preset value.

The active preset is selected by the mouse's hardware DPI button; `0x92` reports
which one is active, so `sensei-dpi-set` writes exactly that preset and then
re-reads the settings, failing unless the reported value equals the request.

## Hardware run

```
$ periferal sensei-settings
raw (64 B): 010207000f00250d4f2c0940...
active preset: 2  preset 1: 800 DPI  preset 2: 1600 DPI

$ periferal sensei-dpi-set --dpi-value 1000 --yes
before: active preset 2 (1600 DPI), preset 1 800 DPI, preset 2 1600 DPI
after:  active preset 2 (1000 DPI), preset 1 800 DPI, preset 2 1000 DPI
verified: the active preset now reads 1000 DPI on the device.

$ periferal sensei-dpi-set --dpi-value 1600 --yes
before: active preset 2 (1000 DPI), preset 1 800 DPI, preset 2 1000 DPI
after:  active preset 2 (1600 DPI), preset 1 800 DPI, preset 2 1600 DPI
verified: the active preset now reads 1600 DPI on the device.
```

No save was issued; both writes are volatile and a replug restores stored
values. The owner separately observed pointer speed change when pressing the
DPI button.

## Why this is stronger than the raw-count attempt

The device reports the exact DPI integer it has accepted, and the tool refuses
to claim success on a mismatch. It needs no ruler, no hand motion, no guessed
distance, no acceleration fiddling and no statistical threshold. The raw-count
doubling measurement is no longer used or claimed.
