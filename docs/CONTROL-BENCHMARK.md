# Gestu Desktop Windows control results

For end-to-end runs with a model choosing actions, see the [control and voice comparisons](benchmarks/desktop-3.1.md).

**18 December 2026** · 3.1.1 working source compared with the local control preview

On this PC, the updated drivers hit **120 of 120** browser targets compared with **60 of 120** in 3.1.1. Windows converted **100 of 100** image points to the expected physical coordinates within 1.5 pixels, up from **25 of 100**. These tests supply the image location. They measure the control code, with no model selecting the point.

## Local latency

Each cell shows 3.1.1 → preview in milliseconds. For browsers, a cycle is the sum of the measured capture and the pointer operation, including the driver's post-action snapshot. For Windows it is capture only. P95 uses the 19th ordered value of 20. The median of each cycle is computed from paired durations, so it can differ from the sum of the two medians.

| Surface | Capture median | Action median | Cycle median | Cycle p95 | Median reduction |
|---|---:|---:|---:|---:|---:|
| Windows overview | 205.4 → 28.6 | — | 205.4 → 28.6 | 210.6 → 29.4 | 86% |
| Windows crop | 73.4 → 12.1 | — | 73.4 → 12.1 | 77.0 → 12.5 | 84% |
| WebView2 overview | 80.9 → 18.5 | 799.8 → 12.3 | 880.7 → 30.9 | 888.6 → 31.2 | 96% |
| WebView2 crop | 27.1 → 16.0 | 799.7 → 11.8 | 827.1 → 27.8 | 831.2 → 27.9 | 97% |
| Chrome overview | 80.9 → 21.6 | 246.8 → 10.7 | 327.9 → 32.3 | 340.2 → 33.5 | 90% |
| Chrome crop | 24.2 → 19.6 | 245.9 → 15.3 | 271.4 → 34.9 | 272.1 → 42.7 | 87% |
| Edge overview | 80.8 → 20.3 | 246.9 → 11.5 | 327.8 → 31.9 | 336.2 → 40.0 | 90% |
| Edge crop | 25.2 → 19.5 | 246.2 → 15.1 | 271.5 → 34.7 | 284.7 → 37.3 | 87% |

A missed action also takes time. The old crop timings include misses, so compare correctness alongside latency. The figures exclude model inference, network service, speech recognition, permission prompts, startup and the test oracle. No paid inference ran. They do not establish end-to-end latency, token savings or visual understanding of real screen contents.

## Correctness

The browser fixture places a 28 × 24 CSS pixel green button at a different location each iteration. It alternates between zero and 128 pixels of vertical scroll. Each run uses a compact overview and a 3× crop starting 50 pixels left and 20 pixels above the target. The test reads the expected pixel in the saved JPEG, then independently counts the intended and unintended DOM click events. Each column is out of 20 per version.

| Browser | Correct pixel in image | Exactly one correct click | Image size |
|---|---:|---:|---|
| WebView2 overview | 20 → 20 | 20 → 20 | 896 × 556 |
| WebView2 crop | 10 → 20 | 0 → 20 | 300 × 120 |
| Chrome overview | 20 → 20 | 20 → 20 | 896 × 571 |
| Chrome crop | 10 → 20 | 0 → 20 | 300 × 120 |
| Edge overview | 20 → 20 | 20 → 20 | 896 × 578 |
| Edge crop | 10 → 20 | 0 → 20 | 300 × 120 |

3.1.1 applied full-viewport scaling to crop pixels. It also passed viewport offsets to the page-relative CDP clip after scrolling. The preview accounts for scroll when capturing, then maps through the crop origin and the encoded image dimensions when acting. Each frame belongs to a specific owner, tab and document. The same transform handles further crops.

The Windows fixture maps a 5 × 5 grid per image through the production mapper on a 1,920 × 1,080 primary display. It compares the points with an independent calculation from the known source rectangle. It sends no physical input.

| Windows case | Within tolerance, out of 25 | Worst error in pixels |
|---|---:|---:|
| Eco, 720 × 405 | 0 → 25 | 802.61 → 0.67 |
| Compact, 896 × 504 | 0 → 25 | 550.35 → 0.57 |
| HD, 1,280 × 720 | 25 → 25 | 0.50 → 0.50 |
| 3× crop of 320 × 180 at (200, 90) | 0 → 25 | 852.64 → 0.67 |

The shortcut parser passed 5/5 cases, up from 3/5. Ctrl+F and Ctrl+Shift+F now join Ctrl+S, F1 and F12. The separate in-memory smoke test produced two GDI views during warmup and two Windows Graphics Capture views. The timed Windows runs use the default on-demand capture and temporary file path on both builds. Their crop test measures a 2× 320 × 180 region. The in-memory agent path and continuous capture are separate from those timings.

## Reproduction

- The baseline was copied from the existing 3.1.1 working tree before the control edits. It included local changes beyond Git HEAD. The comparison uses release-mode Rust test executables, with the same local fixtures added to the copied source. The baseline adapter calls the original `resolve_screen_coords` function. The preview calls the production frame mapper. The shipped executable was left in place.
- Run on Windows x64 with installed Chrome 159.0.8154.108, Edge 159.0.4402.55 and WebView2 159.0.4402.55. Both external browsers use separate disposable profiles and visible windows. The WebView2 host uses an isolated data directory and the visible default profile. A preliminary hidden WebView2 3.1.1 test timed out on pointer dispatch. Both measured builds use the visible host.
- Each version of the eight cases has one warmup and 20 measured iterations. Use the [raw sample file](benchmarks/control-3.1.1.csv) to recompute the tables. It contains timings, dimensions and correctness signals only.
- Build the two test executables with `cargo test --locked --release -p gestu-app --bin gestu -p gestu-tools --lib --no-run`. Pass their paths to [benchmark-control.ps1](../scripts/benchmark-control.ps1) as `-BrowserTests` and `-DesktopTests`, plus `-OutputDirectory`. Use `-RequireCorrect` for the candidate. The desktop benchmark briefly writes the active display to a temporary JPEG and removes each file after measurement. Keep sensitive information off the display during a rerun.
- The release suite passed 603 tests across five packages. Six were opt-in. The browser fixture, two Windows benchmarks and in-memory capture smoke test ran separately. The two unrelated C++ and GGUF tests remained skipped.

## What changed

- [Turn scheduling](../crates/gestu-llm/src/control.rs) serializes dependent actions, stops a sequence on a failed step and invalidates pending work on interruption. [Frame tracking](../crates/gestu-tools/src/control.rs) keeps recent target transforms separate by session. A frame lasts up to 60 seconds. A newer view of the same surface replaces it. A bounded ledger rejects matching actions on a frame or the same explicit intent for up to two minutes. A new screenshot without an explicit intent can permit another click.
- [Windows capture](../crates/gestu-tools/src/capture.rs) reads just the requested region or scales the overview during the GDI copy. [Windows input](../crates/gestu-tools/src/desktop_input.rs) checks coordinates, pointer arrival and inserted event counts, and releases held inputs on cancellation. [Native actions](../crates/gestu-tools/src/native_action.rs) reacquire foreground UI Automation controls for focus, invoke, select, toggle or value changes.
- [Shared browser capture](../crates/gestu-app/src/vision.rs) uses the browser's encoder at the requested scale. A short rendering and DOM stability check replaces fixed waits for ordinary pointer input. A returned snapshot or an explicit expected condition can avoid a separate model request. The benchmark measures a synchronous local page. Sites with delayed updates still need a positive condition.

## How to use the changes

Leave **Live desktop and browser observation** off for ordinary on-demand capture. When enabled, an interactive screenshot can start a local latest-frame buffer for the selected display or tab. It expires with the turn, on interruption, or after at most 15 seconds without a new request. Only explicitly requested views go to the existing model path. Use **Ctrl+Alt+Pause**, the app's Stop control or **“stop control”** in voice mode to invalidate pending control. Already delivered actions cannot be recalled.

Use `desktop_ui_tree` and `desktop_ui_action` on controls that expose native patterns. Pixel actions should carry `frame_id` and `coord_space: "screenshot"`. Use `observe: true` for a fresh result image. Use `expect_title` on Windows or `expect_text` on the browser for local confirmation with a deadline. Reuse the same `intent_id` for the same operation. Delivery alone does not certify success. Inspect an unknown result before trying again.

## Coverage limits

This is the local control portion of [phases 1 and 2](WINDOWS-CONTROL-PLAN.md). The tests do not exercise unrestricted desktop typing, mouse injection into working apps, a user moving between real monitors, RDP resizing, sleep/wake, secure desktop transitions, actual voice recognition or login flows. Native provider calls can still complete after a timeout. Input checks are cooperative. A changed region or a stable document may still have a different semantic meaning. Explicit intents and positive conditions matter for irreversible steps.

Further work includes broader live event subscriptions, stronger physical takeover handling, masking arbitrary sensitive pixels and excluding overlays, and hardware validation across displays. Streaming audio or video to another provider remains disabled and unbenchmarked. The external browser uses a dedicated CDP profile by default. Existing-profile extension control belongs to a later phase.
