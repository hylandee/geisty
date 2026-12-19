# Review queue

Decisions I made without asking, so work could keep moving. Each one is easy
to reverse. Tick an item, or comment on it, and I'll act on it. Answered items
move into `docs/ARCHITECTURE.md` or get deleted.

## M0

- [ ] **Shaders are compiled from source when the app starts**
  (`newLibraryWithSource`). This machine has only the Command Line Tools, so
  there's no `xcrun metal` to precompile a `.metallib`. It costs roughly
  10–50 ms at startup. Installing full Xcode would let `build.rs` precompile
  them.
- [ ] **The objc2 framework crates use their default features**, which pull
  in every API in each framework and slow clean builds. I'll trim them to the
  modules we use once M0 settles.
- [ ] **Apple Silicon only, macOS 14+.** The code uses `NSView`'s display
  link, which needs macOS 14 Sonoma, and the build targets `apple-m1`.
- [ ] **Text is ASCII-only for now.** Any other character draws as `?`.
  Real CSVs will need glyphs rasterised on demand into the atlas, including
  emoji and CJK fallback fonts. I plan to do this early in M1.
- [ ] **Self-hosted benchmark runner: needs you.** Decided: benchmarks
  gate merges on a self-hosted Mac (see `docs/PERFORMANCE.md`). Setting it
  up needs a Mac that stays on, and a runner token from GitHub (repo
  Settings → Actions → Runners → New self-hosted runner). Once it exists, I'll
  add the CI job that compares against a stored baseline and fails at +10%.
- [ ] **Spilled text that starts more than 32 columns off screen to the
  left isn't drawn.** Finding it means checking each empty cell to the left
  on every frame, so the search is capped. Raise the cap if real sheets need
  it.
- [ ] **The sample data leaves the cell after a long phrase empty**, so you
  can see text spill in the demo.
- [ ] **Keyboard input is untested in the running app.** I can screenshot
  the window, but sending keys would take over your screen. Please try
  `hjkl`, `3j`, `gg`, `G`, `42G`, `0`, `$`, `Ctrl-d`/`Ctrl-u`/`Ctrl-f`/`Ctrl-b`,
  the arrow keys, trackpad scrolling, resizing, and dragging the window
  between a Retina and a non-Retina screen. After a key press the status
  line shows `key N ms`, the time from the key press to the frame's GPU
  submission.
- [ ] **Status-line timings are one frame behind.** Each frame shows the
  previous frame's timings, so the first frame reads 0.00. That's fine for
  a debug readout; it becomes a toggle (`:set fps`) in M6.
- [ ] **Live resize draws synchronously** inside `setFrameSize:`, so the
  window never shows a stretched frame. If resizing ever stutters, the fix
  is `presentsWithTransaction`.
- [ ] **The shader test skips when there's no GPU.** GitHub's macOS VMs may
  have no Metal device, so shader compilation is only verified locally.
- [ ] **Two pedantic lints are allowed workspace-wide**,
  `many_single_char_names` and `similar_names`, because geometry code is
  naturally `x, y, w, h` and `x0`/`x1`.
- [ ] **Pixel geometry (`GridMetrics`, `ColumnLayout`, `Viewport`) lives
  in `geisty-core`.** It is pure math with no platform types, and core is
  where M1's column widths and the `H`/`M`/`L` motions will need it. Say if
  you'd rather keep everything about pixels out of core.
- [ ] **Navigation motions landed in M0** (`hjkl`, counts, `gg`/`G`, `0`/`$`,
  page motions), all in `geisty-vim` with keystroke tests. Data-aware
  motions (`w`/`b`/`{`/`}`/`^`) wait for real data in M1.

## Measured (M0, M2 MacBook, release build)

- Building a full 4K frame's instance lists, 5M rows deep: **45 µs**,
  about 0.6% of the 8 ms frame budget (`cargo bench --bench scene`).
  With text spill added: **49 µs** (+8%, including the longer phrases in the
  sample data).
- Idle CPU: **0.0%** (the display link pauses when nothing changed).
- Memory: about 78 MB resident with the window open.
