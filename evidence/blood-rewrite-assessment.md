# Would a full Blood rewrite make Rebind faster, lighter, or smaller?

Assessment date: 2026-12-11. Target: [blood-lang.org](https://blood-lang.org/?v=2).
Question: how much faster / more efficient / lighter would the app be if rebuilt
completely in Blood?

**Verdict: the delta is zero today because there is no compiler, and on the
evidence below it would stay in the low single digits even after one ships.**
Rebind's measurable budget is the macOS window, the text/render toolkit and USB
round-trips — none of which a language change touches. The one real Blood win is
development-loop latency, and that can be captured without changing language.

Everything below is split into **measured** (on this host, this binary) and
**projected** (arithmetic on measured numbers, labelled as an estimate).

## 1. What Blood is today (measured from the site, not assumed)

| Fact | Source |
|---|---|
| No compiler, no language docs, no syntax reference | Site headline and `llms.txt`: "the compiler and language docs land next week"; `index.md`: "The Blood compiler and language docs land next week." |
| Five CLI tools shipped: `bgrep`, `bfd`, `bdu`, `bjq`, `bawk` | `llms.txt`, `/changelog.json` |
| Marketing claims: 1.15–3.26× faster than ripgrep, 1.87× smaller binary; `bfd` <1/3 the RAM; `bdu` 12.6× less RAM | `/index.md` |
| Claimed language features: zero `unsafe`, refinement types, typed effects, no GC, per-function rechecks in 32 ms | `/index.md` |

The toolchain is real, not vapourware in its artifacts: I downloaded
`bgrep-0.1.7-macos-arm64.tar.gz` (1,346,433 B), its SHA-256 matched
`/releases/bgrep/v0.1.7/SHA256SUMS.txt` (`703ec837…21880`), the binary is a
2,728,080 B arm64 Mach-O linking only `libSystem`, and it runs (`bgrep 0.1.7`,
correct count on a two-line fixture).

So the honest framing is: **Blood currently proves it can write fast, small,
self-contained CLI programs.** That is a real result, and it is also the entire
demonstrated surface.

## 2. Where Rebind's budget actually goes (measured)

The app ships its own instrumentation (`--bench-json`), so most of this is
already recorded rather than guessed.

| Metric | Value | Source |
|---|---:|---|
| Shipped GUI binary | 18,982,224 B (19.0 MB, already `strip = "symbols"`) | `dist/Rebind.app/Contents/MacOS/Rebind` |
| CLI binary `periferal` — *all* device/protocol/host logic, no GUI | 823,488 B | `target/release/periferal` |
| Share of the GUI binary that is UI toolkit | 18,158,736 B = **95.7 %** | subtraction |
| Source volume | 32,783 lines `.rs` + 13,179 lines `.slint` | `find`/`wc` |
| Tests | 382 `#[test]` functions | grep |
| Crates in lockfile | 552 | `Cargo.lock` |
| First usable window | 243–668 ms, median 280.5 ms | `evidence/performance.md` |
| Physical footprint (full window) | 34.6–35.8 MiB | `bench-20s.json`, `bench-idle-300s.json` |
| Physical footprint (bare Slint shell, one `Text`) | 25.61 MiB | `minimal-window.json` |
| **Bare AppKit window + one text field** | **20.27 MiB** | measured for this note (Objective-C, `task_info`) |
| Idle CPU | 23 ms per 8 s = **0.32 % of one core** | `bench-20s.json` |
| UI event-loop dispatch p95 | 0.017 ms | `bench-idle-300s.json` |
| **50 full Sensei apply transactions through the codec** | **`simulated_session_ms: 0` → <1 ms total** | `bench-20s.json` |
| HID enumeration + classify of both attached devices | **~10 ms** (incl. ~5 ms process start) | `periferal inventory`, 5 runs |
| Incremental `cargo check -p configurator` | 16.5 s | measured for this note |

Two of these numbers decide the question.

- **The device code is already ~free.** Fifty complete apply transactions —
  every HID report encoded, queued and dispatched — cost under one millisecond
  in total. Blood cannot make fast code meaningfully faster.
- **Startup is not I/O.** Enumerating and classifying both real keyboards/mice
  takes ~10 ms; the first usable window takes ~280 ms. The other ~270 ms is
  window creation, font/text-engine init and the first software-renderer paint.

## 3. Attribution of the budget

| Component | Startup | Memory | Binary | Mutable by a language rewrite? |
|---|---:|---:|---:|---|
| AppKit / window server floor | large | 20.27 MiB | — | No |
| Slint + tiny-skia + parley/swash + unicode tables + fonts | large | ~5.3 MiB | 18.16 MB | Only by *reimplementing the toolkit* |
| Rebind device/protocol/state code | ~10 ms | ~10.2 MiB | 0.82 MB | Yes — and it is already <1 ms per 50 applies |

The 10.2 MiB app-side figure is the difference between the full window
(35.8 MiB) and the bare shell (25.6 MiB); it includes the device rows, control
tree, profile store and worker state. The 5.3 MiB Slint figure is the difference
between the Slint shell and the AppKit floor.

## 4. Feasibility, before performance

These are blockers, not optimisations. Any one of them makes "rebuild completely
in Blood" undefined rather than merely expensive.

1. **No compiler.** Nothing can be built today.
2. **No FFI or interop story anywhere in the published material.** The site
   advertises "zero `unsafe`", "zero C" and "there is no `unsafe` keyword"; the
   full text (`llms-full.txt`) never mentions FFI, C interop, extern, bindings to
   a system framework, or a GUI toolkit. A macOS desktop app *must* reach
   AppKit/IOKit/CoreFoundation, and Rebind specifically must reach IOKit HID
   (today via hidapi's C library, which is why even the 823 KB CLI is not
   "zero C"), `CGEventPost` for G-key posting, `AXIsProcessTrusted` for TCC
   state, and `task_info` for its own footprint measurement.
3. **No UI toolkit, renderer, or text stack.** That is 95.7 % of the shipped
   bytes and the 5.3 MiB shell cost; Rust's equivalents (Slint, tiny-skia,
   parley, swash) have no Blood counterpart.
4. **Concurrency is undocumented.** Rebind needs a device worker thread, a remap
   supervisor, a device watcher and App Nap integration. `bfd` is parallel, so
   threads evidently exist, but nothing about the model is published.
5. **No macOS framework bindings, entitlements, or packaging story.** Codesign,
   `.app` layout and TCC prompts are all in Rebind's current scope.

## 5. Projection, if a complete Blood toolchain existed

Two columns: a *ceiling* that assumes Blood also reimplements the toolkit at
parity with Slint's Rust implementation, and a *realistic* case where the
toolkit is not rewritten (because it is the nine-figure part of the job).

| Dimension | Measured today | Realistic | Absolute ceiling | Basis |
|---|---:|---:|---:|---|
| First usable window | 280 ms | ~278 ms (−0–2 %) | ~272 ms | only ~10 ms is app code; 243–668 ms run noise dwarfs it |
| Idle CPU | 0.32 % | unchanged | unchanged | event loop + 5 s safety poll + 10 s refresh are timer/syscall bound |
| Apply latency | <20 µs/transaction | unchanged | unchanged | USB round-trip dominates; `simulated_session_ms: 0` |
| Physical footprint | 35.8 MiB | 33–35.8 MiB (−0–8 %) | ~26 MiB (−27 %) | 20.27 MiB is the OS floor; needs a full toolkit rewrite to reach the ceiling |
| Shipped size | 19.0 MB | 18.6–19.0 MB (−2 %) | ~11–13 MB (−31–45 %) | 95.7 % is toolkit; ceiling applies Blood's 1.5–1.87× to *everything* |
| Incremental recheck | 16.5 s | 32 ms (claimed) | 32 ms (claimed) | **the one genuine, large win — vendor claim, unverified** |

The vendor's own evidence for size and RAM comes from CLI data-processing
programs — `bdu`'s 12.6× is a data-structure/algorithm result (hardlink LCA
dedup), not a codegen result — so applying those ratios to a GUI is the weakest
assumption in the table, not the strongest.

## 6. What would actually deliver the goal

The user-visible goal behind the question is "faster, lighter, smaller". Those
levers are all inside the current stack:

1. **Trim the ~10.2 MiB of app-side memory** — the cheapest real win, up to
   −28 % footprint, and it is Rebind's own code.
2. **Startup:** ~270 of 280 ms is window, font-DB and first-paint cost. Options
   are a narrower font set / lazily initialised text stack, and deferring the
   unknown-device probe. A language change cannot touch this.
3. **Size:** consider Slint feature trims (accessibility, unused unicode
   scripts) or a different renderer, not a different language.
4. **Dev loop:** capture Blood's headline benefit by splitting `configurator`
   into smaller crates so `cargo check` recompiles less than 25 k lines plus
   Slint codegen. This is the 16.5 s → low-seconds path, available now.

## 7. Recommendation

Do not plan a Blood rewrite. Blood is a credible fast-CLI toolchain with no
compiler, no interop and no UI stack; Rebind's cost centre is the macOS window
and text/rendering toolkit, not language-level code generation. Revisit only if
Blood ships (a) a compiler, (b) documented FFI to Objective-C frameworks, and
(c) a GUI/text stack — and even then expect single-digit percentage gains except
in the edit-check loop.

This note records a *reasoning* result from published vendor material plus
measurements on one host. It does not claim Blood is slow, nor that a future
Blood could not host a fast GUI — only that today, and under its published
design, the rewrite is not the lever for this app's speed, memory or size.
