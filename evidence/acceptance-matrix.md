# Mac release acceptance matrix (draft, awaiting owner hardware rows)

This matrix separates evidence classes on purpose. A fixture pass, a successful
USB transfer and a physically observed effect are different facts, and only the
last one can release a user-visible control.

Status legend: **fixture** = encoder/golden-report test; **USB** = the write was
accepted by the device (transport result); **physical** = the owner observed the
effect; **n/a** = not applicable.

| Capability | Device / collection | fixture | USB | physical | Quit behaviour | Power-cycle behaviour | Undo | Permission | Release status |
|---|---|:--:|:--:|:--:|---|---|---|---|---|
| Firmware read | Sensei `1038:1722` / `ffc0:0001` | pass | pass (`24 01` → 1.24) | n/a (read-only) | none | none | n/a | none needed | released |
| Firmware read | K95 `1b1c:1b2d` / `ffc2:0004` | pass | pass (feature-latched `0e01...` → 3.41) | n/a | none | none | n/a | none needed | released |
| Logo RGB | Sensei / `ffc0:0001` | pass | **not yet sent by this app** | **pending owner** | volatile: reverts on replug (unverified) | reverts unless saved (unverified) | re-apply / replug | none needed | awaiting hardware |
| Wheel RGB | Sensei / `ffc0:0001` | pass | not yet sent | pending owner | as above | as above | re-apply / replug | none needed | awaiting hardware |
| DPI preset 1/2 | Sensei / `ffc0:0001` | pass | pass (volatile 800 write during research, accepted) | **pending owner** | volatile without Save | reverts without Save (unverified) | re-apply | none needed | awaiting hardware |
| Eight-button map | Sensei / `ffc0:0001` | pass | not yet sent | **pending owner** | volatile without Save | reverts without Save (unverified) | re-apply full map | none needed | awaiting hardware |
| Save to device | Sensei / `ffc0:0001` | pass | not sent | n/a | persistent | persistent | **cannot restore old values** | none needed | **blocked on owner decision** (flash write; no read-back) |
| Static keyboard RGB | K95 / `ffc2:0004` | pass | not yet sent | **pending owner** | ends when app quits (exit sequence sent) | onboard lighting returns after exit/replug | Stop lighting / quit | none needed | awaiting hardware |
| K95 mode exit | K95 / `ffc2:0004` | pass | not yet sent | pending owner | sent on quit via worker shutdown | unplug also exits | `k95-leave` | none needed | awaiting hardware |
| Onboard save (K95) | K95 / `ffc2:0004` | n/a | not attempted | n/a | n/a | n/a | n/a | n/a | **blocked**: no documented, restorable format; not offered |
| Hardware key remap (K95) | K95 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | **blocked**: no key→key field on this PID |
| Host-only key remap | K95 via `hidutil` | pass (merge/conflict tests) | not applied | **pending owner** | ends at logout/reboot/reconnect | lost on reconnect | `k95-keymap --restore` | may need Input Monitoring | awaiting hardware + permission row |
| G-key binding | K95 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | **unavailable** in this release |
| Per-key lighting / LightEdge | K95 | not implemented | n/a | n/a | n/a | n/a | n/a | n/a | **not offered** (no validated key/zone addressing yet) |
| Second identical device | any | pass (ambiguous-row unit test) | n/a | pending owner | n/a | n/a | n/a | n/a | owner must select target; never auto-writes |
| Unknown device | any | pass (discovery-only) | n/a | n/a | n/a | n/a | n/a | n/a | discovery only |
| Vendor apps closed | both | n/a | read/query verified with iCUE/GG not running | pending owner with vendor services inactive | n/a | n/a | n/a | n/a | awaiting hardware |

## Owner checks that would promote rows

1. `sensei-logo --color '#00ff00' --hold 20 --yes`, observe the logo, then
   replug to restore stored lighting (nothing was saved).
2. `sensei-apply --logo '#00ff00' --wheel '#0000ff' --dpi1 800 --dpi2 1600 --yes`,
   observe both zones and toggle DPI with the mouse's DPI button.
3. `k95-color --color '#0000ff' --hold 20 --yes`, observe all keys blue, type in
   a blank document, confirm onboard lighting returns after the automatic exit.
4. `sensei-button --index 5 --keyboard 0x68 --yes`, press the side button in a
   blank document, expect F13 (or the chosen key), confirm the other buttons and
   primary click still work.
5. With the app open, unplug and replug each device; confirm rows disappear and
   return and that typing/pointing never stops.
6. `k95-keymap --set 0x04 0x05 --yes` (A→B) in a blank window, confirm B types,
   then `k95-keymap --restore --yes`; note whether the mapping survives a
   reconnect.
7. Run the same checks with iCUE and SteelSeries GG/Engine fully quit and their
   services stopped.

Every command prints exactly what it will send and requires `--yes`; dry runs
(`--dry-run`) print the bytes without touching a device.
