# DPI verification protocol (rigid stops, measured travel)

This replaces the withdrawn “wave the mouse about 10 cm” procedure. It is a
controlled physical comparison with fixed travel and a consistency check; no
human timing and no guessed distance.

## Equipment

* A ruler marked in millimetres.
* Two rigid stops that will not move when the mouse touches them (books, wood
  blocks, clamps). Their inner faces define the travel.
* The Sensei 310 on a mousepad, cable free, moving flat (no lifting/tilting).
* The two stops and the same mouse are used for both windows.

## Setup

1. Place the stops so the mouse body fits between them with a gap you can
   measure. The gap value does not need to be 10 cm or any round number; it must
   be **fixed** and **measured**. Example: inner faces 200 mm apart.
2. Measure the inner-face gap with the ruler and record it (e.g. 200 mm).
3. Start with the mouse touching the left stop. Do not start in the middle.

## Procedure

1. Stage both preset values (volatile; nothing is saved):

   ```sh
   ./target/release/periferal sensei-apply \
     --logo '#00ff00' --wheel '#00ff00' \
     --dpi1 800 --dpi2 1600 --yes
   ```

2. **Window 1** — recording is read-only:

   ```sh
   ./target/release/periferal sensei-dpi-window --passes 10 \
     --out evidence/hardware/dpi-window-1.json
   ```

   Start moving immediately: left stop → right stop → left stop, continuously,
   speed irrelevant. The tool counts completed traversals and exits after ten.
   It does not need a cue or a timed window.

3. Press the mouse's **DPI button once**. The hardware button selects the
   active preset; the `0x53` command only stages values.

4. **Window 2** — identical commands, 10 passes:

   ```sh
   ./target/release/periferal sensei-dpi-window --passes 10 \
     --out evidence/hardware/dpi-window-2.json
   ```

## Analysis criteria (decided before looking at the result)

* Each window must complete **10/10** passes.
* Each window's per-pass **coefficient of variation must be ≤ 3 %**. A higher CV
  means the stops moved, the mouse was lifted, or turns were cut short; redo the
  window instead of using its ratio.
* Ratio = mean(window 2) / mean(window 1).
  * If window 1 was on 800 and window 2 on 1600, expect **2.00**, accept
    1.90–2.10.
  * If the toggle went the other way, expect **0.50**, accept 0.47–0.53.
* If the ratio is about 1.0 despite 10/10 passes and low CV, the preset staging
  or the button did not change the active preset: record DPI scaling as
  **unverified**, not failed-open.

## Why this is valid

* Rigid stops fix the travel distance; speed does not affect raw HID counts.
* The tool sums raw `|dx|` from the pointer collection, so OS pointer
  acceleration is not involved.
* Per-pass CV turns setup mistakes into a visible check instead of noise.
* The hardware button is the only documented way to select the active preset;
  the protocol uses it explicitly between windows.

## What the owner is asked to provide

1. The measured stop gap (mm).
2. Confirmation the stops are fixed and the mouse stays flat.
3. Ten-plus passes per window. No timing, no guessed distance.

Results go into `evidence/hardware/owner-checks-*.md` and the acceptance matrix;
until then the 2× raw-count claim remains **unmeasured**.
