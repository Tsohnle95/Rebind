# Guided DPI measurement page

This is the measurement procedure. It needs no ruler, no guessed distance, no
timed beeps and no hand-placed stops.

## Launch

```sh
./target/release/periferal-ui --dpi-guide   --dpi-guide-out evidence/hardware/dpi-guide-last.json
```

The page opens on the AOC display and writes the completed run to the given
path (or to `dpi-guide-last.json` in the profile directory when omitted). It contains two fixed markers, **START** and
**END**, and a status area.

## Procedure

1. Put the mouse on the pad as usual. Click **Start window 1**.
2. The page moves the pointer to START. Guide the pointer across the page to
   END. The page counts the traversal, moves the pointer back to START and asks
   for the next pass; do five passes. Speed does not matter.
3. When window 1 finishes, the page shows the mean counts and the per-pass
   coefficient of variation, and tells you: **“Press the mouse's DPI button once,
   then click Start window 2.”**
4. Press the hardware DPI button once, then click **Start window 2** and guide
   five more passes between the same markers.
5. The page restores pointer acceleration and shows both means, both CVs, the
   ratio and a verdict.

## What makes it valid

* **Fixed cursor span:** the markers are at 15 % and 85 % of the same window, and
  the tool warps the pointer to START before every pass. No distance is guessed
  and no timing window is used.
* **Pointer acceleration is disabled** for the measurement (`HIDPointerAcceleration`
  set to 0 and restored afterwards), so raw HID counts across the fixed span are
  proportional to the active DPI preset instead of speed.
* **Five passes per window.** Per-pass variation is reported as a quality
  indicator; it is not a perfection gate. The verdict uses the ratio, which for
  a real 2× change is far outside normal hand variation. The page also uses a
  non-blocking HID read and 1 ms cursor polling so overshoot past END does not
  depend on how fast the pass was.
* **Hardware selector:** the DPI button is the documented way to change the
  active preset; the 0x53 command only stages values.

## Verdict rules (fixed in advance)

* Both windows must record 5/5 passes.
* Ratio (window 2 mean ÷ window 1 mean) within **1.80–2.20** → about half the DPI
  in window 2; within **0.45–0.55** → about double the DPI in window 2. A CV
  above 12 % is reported as “noisy” context, not a failure.
* Ratio within **0.85–1.18** → **NO DOUBLING**.
* Anything else is **INCONCLUSIVE**, with the measured numbers shown so the
  setup can be corrected. A human hand is not expected to hit a tight CV; the
  effect being measured is a factor of two, not a few percent.

Raw counts, per-pass values, means, CVs and the ratio are shown on the page.
Results are recorded in `evidence/hardware/owner-checks-*.md` and the
acceptance matrix.
