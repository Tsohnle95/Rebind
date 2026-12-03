# K95 G-key binding — physical result (2026-12-02)

## Protocol

The K95 does not send G1–G6 as ordinary HID usages. In Corsair software mode
(`0x07 0x04 0x02`, key routing `0x07 0x40` with `IN_HID|IN_CORSAIR`, commit
`0x07 0x05 0x02 0x00 0x03 0x00`), input report `0x03` carries a 152-bit bitmap:
G1–G6 are bits 120–125. This matches ckb-next's `N_KEYS_HW`/`keymap` layout.

## Scan

The in-app **SCAN G-KEYS** control reported, in order:

```
G-key scan started in software input mode
G-key scan: G1 down / released
G-key scan: G2 down / released
G-key scan: G3 down / released
G-key scan: G4 down / released
G-key scan: G5 down / released
G-key scan: G6 down / released
G-key scan stopped; hardware input mode restored
```

## Binding

G1 was bound to `B` (HID usage 0x05). The owner enabled the remap and confirmed
that pressing G1 typed `b`. Log:

```
G-key remap started in software input mode
G-key remap: G1->0x05 (pressed: G1)
G-key remap: G1->0x05 (pressed: none)
G-key scan/remap stopped; hardware input mode restored
```

## Properties and limits

- Host-side only: the app listens for G bits and posts the chosen key. Firmware
  macros are not written; the binding runs only while Start G-Key Remap is
  active and the app is running.
- Requires macOS Accessibility permission for the app.
- Stop/shutdown releases held keys and restores hardware input mode.
- Currently one key per G key; chords/text macros are not implemented yet.
- Targets persist in `gkeys.json` next to the profiles from the next build.
