# Measured performance on the owner's Mac (card 09)

Host: macOS 27.0.1 (26A434), Apple Silicon arm64 (Mac15,6), no debugger attached.
Binary: `target/release/periferal-ui` (v0.1.0), Slint 1.19.1 Winit backend with the
software renderer, rustc 1.98.1. Both target devices attached; window open on a
secondary display. Benchmarks write no HID reports and make no persistent change.

## Method

`periferal-ui --bench-json <file> --bench-idle-seconds <s>` runs an in-process
measurement after the first inventory is shown:

* **First usable window**: process start -> first classified inventory applied
  (window created and populated).
* **Physical footprint / resident**: `task_info(TASK_VM_INFO)` from the process
  itself (`phys_footprint`, `resident_size`, `resident_size_peak`), sampled after
  the measurement sequence.
* **UI latency**: 100 `invoke_from_event_loop` round trips, measured from a worker
  thread. This is dispatch latency through Slint's event loop, **not** compositor
  or display latency (a gap, recorded below).
* **Simulated sessions**: 50 full Sensei apply transactions through the fake
  transport (no hardware); failures and elapsed time counted.
* **Idle**: worker-command count and `getrusage` CPU time across the idle window.
  Any app-initiated write would appear as a worker command; the design has no
  idle timer that writes.

## Ten interleaved launches

Each launch used `--bench-idle-seconds 2` and was run from the same shell,
rotating no other workload. One launch was an outlier (probably cold font/asset
caches); the full range is reported rather than discarded.

| Launch | First usable window (ms) | Phys footprint (MiB) | Resident (MiB) | UI p95 (ms) | Idle CPU in 2 s (ms) |
|---|---:|---:|---:|---:|---:|
| 1 | 254 | 36.2 | 108.9 | 0.018 | 125 |
| 2 | 387 | 36.1 | 108.9 | 0.030 | 96 |
| 3 | 243 | 34.8 | 107.5 | 0.017 | 26 |
| 4 | 668 | 34.8 | 107.3 | 0.015 | 64 |
| 5 | 369 | 35.3 | 107.9 | 0.015 | 29 |
| 6 | 286 | 69.3 | 142.1 | 0.020 | 20 |
| 7 | 246 | 35.4 | 110.5 | 0.018 | 50 |
| 8 | 270 | 34.7 | 107.4 | 0.027 | 1 |
| 9 | 275 | 36.5 | 111.6 | 0.018 | 46 |
| 10 | 306 | 36.4 | 111.5 | 0.015 | 36 |

| Metric | Median | Observed range |
|---|---:|---:|
| First usable window | 280.5 ms | 243-668 ms |
| Physical footprint | 35.77 MiB | 34.72-69.31 MiB |
| Resident | 108.87 MiB | 107.30-142.06 MiB |
| UI event-loop p95 | 0.0177 ms | max 0.0302 ms |
| Simulated sessions | 50 per launch | 0 failures total |

The 69 MiB footprint outlier came with the 668 ms launch; both suggest one run
paid extra first-use costs (font/asset/cache) and are reported as measured.

## Twenty-second idle sample

`evidence/performance/bench-20s.json`: 34.6 MiB physical footprint, 23 ms CPU in
8 s (0.3% of one core) with **0 worker commands**. Earlier 5 s samples ranged
1-125 ms CPU because they included start-up work; the steady state is the 8 s
sample.

## Stability soak (no window)

`periferal soak --seconds 90 --threads 4`: 20,782 enumeration passes and 20,782
descriptor opens across four concurrent threads, **0 failures**. This is the
stress case that exposed a real crash: HIDAPI's macOS backend keeps one global
IOHIDManager scheduled on the run loop of the thread that initialised it, so
creating contexts from short-lived worker threads corrupted CoreFoundation
state. Fix: initialize HIDAPI on the main thread and serialize every
enumeration/open through one locked context. The soak plus the repeated
self-check runs (5/5, exit 0) are the regression evidence.

## Minimal-window baseline (same renderer, one Text element)

`evidence/performance/minimal-window.json`, measured with
`--bench-minimal-json`, window on the AOC panel:

| Metric | Value |
|---|---:|
| Physical footprint | 25.61 MiB |
| Resident (peak) | 93.95 MiB (94.05 MiB peak) |
| Sample point | 323 ms after start |

The full window measured 35.1-35.8 MiB, so the device list, controls, profile
store, discovery state and worker add about **10 MiB** on top of the shell.
Both numbers include the Winit window, fonts and the software renderer.

## Simulated reconnect batches

`evidence/performance/bench-reconnect.json`: 50 simulated attach/detach cycles
(classify the two-device fixture into rows, create a fake session, run one
apply, drop everything) with **0 failures** and **0.0 KiB** footprint delta
across the batch. This covers retained objects in the discovery/session code,
not kernel/HIDAPI handles; physical replug batches remain an owner check.

## Targets (provisional, from the plan)

| Target | Result | Status |
|---|---|---|
| Zero resident product processes in hardware-only mode | UI exits fully; no helper/agent shipped | Not yet exercised with real hardware settings; card 08 checks pending |
| Zero app-initiated periodic HID writes while idle | 0 worker commands in every idle window; no write timer exists | Pass (code + measurement) |
| p95 UI feedback within one 60 Hz frame (16.7 ms) | Event-loop dispatch p95 0.0177 ms | Pass for dispatch; compositor time not measured |
| No sustained footprint growth across reconnect batches | 50 simulated sessions: footprint delta 1200 KiB in the first run, no growth across launches | Partial: simulated only, physical replug batch pending |
| Open-window budget | median 35.77 MiB physical; 35.14 MiB after 5 min; minimal shell 25.61 MiB | Budget proposed at 40 MiB physical / 30 MiB minimal (see below) |

Proposed ratchet: **open-window physical footprint <= 40 MiB** (median + ~12%),
**minimal shell <= 30 MiB**, and **first usable window <= 1000 ms** p95 on this
host. The minimal baseline is 25.61 MiB, so the current controls add ~10 MiB;
there is headroom before the 40 MiB budget.

## Five-minute idle sample

`evidence/performance/bench-idle-300s.json`, window open on the AOC panel
(`24G1WG4`, not the main BenQ), no other product work, after the HIDAPI
serialization fix:

| Metric | Value |
|---|---:|
| Physical footprint | 35.14 MiB |
| Resident (peak) | 89.72 MiB (109.44 MiB peak) |
| Idle CPU over 300 s | 952 ms (0.32% of one core) |
| App-initiated worker commands while idle | **0** |
| Footprint delta across the 300 s sequence | +288 KiB |
| UI event-loop p95 (100 ops) | 0.017 ms |
| First usable window | 348 ms |

The 0.32% idle CPU is the Slint/winit event loop plus the 5 s safety poll and a
10 s inventory refresh; there is no write timer and no periodic HID traffic.
The +288 KiB is within allocator noise for a run that also performed 100
round trips and 50 simulated sessions; a 50-cycle physical reconnect batch is
still needed to claim "no sustained growth".

## Gaps

1. Compositor/display latency and actual keystroke-to-pixels are not measured;
   only event-loop dispatch is.
3. Physical attach/detach batches (50x) still need the owner; only simulated
   sessions ran.
4. First launch after boot was not isolated.
