# Owner-observed hardware checks — 2026-11-30

Owner present, watching the devices. Commands were run from the CLI only; no
window was opened for these checks. Host macOS 27.0.1 (26A434), arm64. Both
devices attached. `iCUEUpdateService` was running (iCUE5's updater); the main
iCUE app, SteelSeries GG/Engine and their device daemons were not observed.
The device paths below do not go through vendor software.

## 1. Sensei 310 logo colour

```
periferal sensei-logo --color '#00ff00' --hold 20 --yes
```

Wrote FEATURE `5b0000e803...01ff0000ff0000` (35 B payload / 36 B framed).

Observed: **logo turned solid green**; pointing/clicking unaffected.
Persistence: no `0x59` save was sent, so this was volatile. The owner then asked
to keep green as part of a saved profile rather than restoring a different
colour; restore path is unplug/replug (device-stored lighting) or re-applying a
profile.

## 2. K95 static colour and typing

```
periferal k95-color --color '#0000ff' --hold 20 --yes
periferal k95-color --color '#00aa44' --hold 25 --yes     # typing window
```

20-packet plan: software-mode entry (routing table for 152 keys), 12 colour
packets, then `07 04 01` twice.

Observed: **all keys turned blue** in the first run. In the second run the owner
**typed while software lighting was active and typing worked normally**. After
the automatic exit sequence, **onboard lighting returned** within the expected
time. No keepalive traffic; the exit sequence is sent by the tool and by the
app's worker on quit.

## 3. Sensei independent zones and DPI

```
periferal sensei-apply --logo '#00ff00' --wheel '#0000ff' --dpi1 800 --dpi2 1600 --yes
```

Observed: **logo green and wheel blue at the same time**, pointer unaffected.
Owner pressed the mouse's DPI button and **the pointer speed changed**, matching
the two presets. Raw-count doubling at 800 vs 1600 was not measured (no ruler
test yet); this is recorded as the remaining card 04 measurement.

## 4. Stored profile

Owner asked to keep green mouse (logo + wheel) and blue keyboard as a profile.
Saved through `periferal profile-save` to
`~/Library/Application Support/dev.periferal.configurator/profiles.json`
(schema 1, ids `default-sensei-310` / `default-k95-platinum`, name "Daily").
The final state applied to the mouse after the zone test was logo+wheel green,
DPI 800/1600, again volatile (no save).

## Restore status

* Mouse lighting/DPI: not saved; unplug/replug restores the device-stored state.
  The saved profile reapplies green/800/1600 on demand.
* Keyboard: exit sequence sent; onboard lighting confirmed back.
* No flash write of any kind was performed during these checks.

## 5. Sensei side-button remap

```
periferal sensei-button --index 5 --keyboard 0x05 --yes   # button 5 -> 'b'
```

Observed: pressing the side button in a blank document **typed 'b'**; primary
click and the other buttons still worked. Nothing was saved; the default map was
restored immediately afterwards with
`sensei-button --index 5 --mouse 5 --yes` (volatile).

## 6. K95 host-only key remap (negative result)

```
periferal k95-keymap --set 0x04 0x05 --yes   # A -> B on the K95 service
```

`hidutil` reported the mapping on service RegistryID `1000b2fc9`
(`src 4 -> dst 5`), but typing `a` on the K95 **still produced `a`**. The
built-in keyboard still typed `a` as expected. The mapping was removed with
`k95-keymap --restore --yes` and the service reports no entries again.

So the documented `UserKeyMapping` property is accepted on macOS 27 for this
service but did not affect typing in this configuration. Possible causes:
the K95 exposes several top-level keyboard collections and the matched service
may not be the one delivering keystrokes; `hidutil` canonicalised the usage
(0x700000004 -> 4); or the OS now requires a different permission/API path.
This capability is therefore **not released** and the window does not offer it.

## 7. Window, profiles and reconnect (owner-driven UI session)

The packaged app was launched on the AOC panel (`24G1WG4`) with the saved
profile loaded.

* The device list showed both rows and both were selectable (click or Tab +
  arrow keys). This exposed a regression: the list model had stopped being
  populated during the UI refactor; it is fixed and the rows are back.
* With the mouse selected, the controls showed the stored colours: logo and
  wheel **R 0 / G 255 / B 0**, DPI 800 and 1600. With the keyboard selected,
  **R 0 / G 0 / B 255**.
* Unplugging the mouse and replugging it: the row returned **within about five
  seconds** (native notification or the 4 s backstop poll).
* Closing the window with the red button left **no product process** running
  (`pgrep` empty) and no new crash report.

UI notes fixed after the session: dark/light theme colours now come from the
Slint palette (the first build drew dark-theme text on hard-coded white panels,
so controls looked invisible), and the Apply button no longer requires editing
a field before it can apply the loaded profile.

## 8. DPI raw-count attempts (inconclusive for the 2× claim)

The DPI tool sets preset 1 = 800 and preset 2 = 1600, then reads raw pointer
reports. Two problems surfaced:

1. **Setting a preset does not make it active.** The first run measured the same
   active preset in both windows: 30,488 vs 29,919 counts, ratio 0.981. That is
   not evidence about the presets; it is evidence that the host cannot select
   the active preset through `0x53`.
2. **The hardware DPI button is the selector.** A second test measured one
   10 s window (40,399 counts), asked the owner to press the DPI button once,
   and measured again (31,499 counts, ratio 0.78). Travel was not controlled, so
   the ratio cannot distinguish a preset change from a different sweep
   distance. The owner had already observed the pointer speed change when
   pressing the button (section 3).

The tool now stages both presets, pauses 6 s after the first window with a
"press the DPI button once" prompt, and measures a second window; it also tells
the operator to use two fixed marks and the same number of sweeps. A controlled
run is still required before the card 04 "approximately double raw counts"
claim can be made. It remains recorded as **not measured**, while the toggle's
visible speed change is owner-observed.
