# Performance

Speed is geisty's main feature. A change that makes geisty measurably slower
is a bug, even if it adds a feature.

## Budgets

These are measured on Apple Silicon (M1 or later) with release builds. Each one
has a criterion benchmark. There is no remote CI: before a change that could
affect a budget, save a baseline with `cargo bench -- --save-baseline main`,
then compare with `cargo bench -- --baseline main`. A slowdown of more than 10%
needs a fix or a written justification in the commit message. The pre-push hook
only checks that the benchmarks still run.

- **Open a 1 GB / 10M-row CSV:** the first screen is scrollable in **under 1 s**.
- **Keypress to frame:** **under 8 ms**, which is one frame at 120 Hz on
  ProMotion displays.
- **Recalculate after a single-cell edit:** **under 1 ms**.
- **Column formula over 10M rows:** **under 100 ms**.
- **Sort or filter 10M rows:** **under 500 ms**.
- **Save to `.geisty`:** at disk speed.

When you add a feature that could affect a budget, add or extend its benchmark
in the same PR.

## Rules

### 1. Measure first, then measure again
- **Don't guess:** never "optimise" without a benchmark or a profile that shows
  the problem. Put the before and after numbers in the PR description.
- **Profiling build:** profile with `cargo build --profile profiling`. It has
  release speed and full debug info.
- **Tools:** use Instruments (Time Profiler, Allocations, Metal System Trace)
  or `samply record`.
- **Benchmark size:** benchmarks run on realistic data sizes (10M rows), not
  toy inputs. Run them with `cargo bench`.

### 2. The main thread is sacred
- **Never wait on the engine:** the main thread never blocks on the engine,
  disk I/O, a lock held by another thread, or anything that grows with data
  size.
- **Bounded work:** work on the main thread is bounded by what is visible,
  which is at most a few thousand cells per frame.
- **Slow work:** anything that could take more than 1 ms goes to the engine
  thread or the rayon pool. It shows progress and can be cancelled.

### 3. Data layout beats clever code
- **Columns, not rows:** store data in typed, contiguous columns (`Vec<f64>`,
  interned string ids, bitmaps). Avoid per-cell `enum`s in hot paths and never
  use a `Box` per cell.
- **Chunks:** work in chunks of 4096 rows. A chunk fits in cache, is the unit
  of copy-on-write, and is the unit of parallel work.
- **Strings:** intern repeated strings. Store string data in one big arena and
  give cells `(offset, len)` or ids, not one `String` per cell.
- **Struct size:** keep hot structs small and `Copy` where possible. Check
  sizes with `const _: () = assert!(size_of::<Cell>() <= 16);`.
- **Prefer:** `Vec` plus indices over pointer-chasing structures (linked lists,
  `BTreeMap` of boxes, `Rc<RefCell<..>>` graphs).

### 4. Allocation discipline
- **Hot loops:** no allocation inside a hot loop (per cell, per row or per
  frame). Reuse buffers: `clear()` keeps capacity.
- **Pre-size:** use `Vec::with_capacity` or `reserve` when the size is known.
- **Short collections:** use `SmallVec` or arrays for collections that are
  usually short.
- **Formatting:** avoid `format!` and `to_string()` in hot paths. Write into a
  reused buffer with `write!`.
- **Renderer:** the renderer builds each frame's instance buffers in place and
  does not allocate per frame once warm.

### 5. Concurrency without contention
- **Ownership over locks:** pass ownership through channels, and share
  immutable snapshots (`Arc` chunks). Don't share mutable state behind locks.
- **When a lock is unavoidable:** use `parking_lot` and never hold it across
  I/O or across a chunk of bulk work.
- **Parallel work:** use rayon for data-parallel work. Split by chunk, not by
  row. Don't spawn ad hoc threads.
- **`Arc` clones:** write them as `Arc::clone(&x)` so each refcount bump is
  visible (clippy enforces this).

### 6. Hashing, parsing and I/O
- **Hashing:** use `FxHashMap` / `FxHashSet` (rustc-hash) or ahash. Clippy
  forbids std `HashMap`/`HashSet` because SipHash is slow.
- **Big files:** memory-map large files. Parse from `&[u8]`, not from `String`
  or lines, and skip UTF-8 validation when the data is known to be ASCII.
- **CSV parsing:** find chunk boundaries first, then parse chunks in parallel.
  Parse the visible rows first.
- **Writing:** use buffered I/O for writes. Write untouched CSV rows by copying
  their original bytes.

### 7. GPU rendering
- **Draw calls:** one instanced draw call for cell backgrounds and borders, and
  one for glyphs.
- **Glyphs:** Core Text rasterises them once into an atlas. Look them up by
  `(font, glyph, size)`.
- **Visible cells only:** only build data for visible cells. Scrolling moves an
  offset and doesn't rebuild everything.
- **Redraw only on change:** no busy render loop. An idle geisty uses 0% CPU.

### 8. Generics and dispatch
- **Hot paths:** prefer generics or `enum` dispatch over `dyn Trait`. Trait
  objects are fine at cold boundaries (config, commands, plugins).
- **Inlining:** add `#[inline]` only to small functions that cross a crate
  boundary and show up in a profile.

### 9. `unsafe` for speed
- **Last resort:** use it only when a benchmark shows a real gain that safe
  code can't get, for example `get_unchecked` in a proven hot loop.
- **Every block:** has a `// SAFETY:` comment (clippy enforces this) and a test
  that exercises its edge cases. Run `cargo miri test` on the crate when you
  can.

## Release build settings

These are already set in `Cargo.toml` and `.cargo/config.toml`; don't weaken
them without a benchmark.

- `lto = "fat"`, `codegen-units = 1`, `opt-level = 3`
- `-C target-cpu=apple-m1` (every supported Mac has at least an M1)
- In dev builds, dependencies are compiled with `opt-level = 3`, so debug
  builds stay usable on real data.
