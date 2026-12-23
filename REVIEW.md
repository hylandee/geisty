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
- [ ] **Spilled text that starts more than 32 columns off screen to the
  left isn't drawn.** Finding it means checking each empty cell to the left
  on every frame, so the search is capped. Raise the cap if real sheets need
  it.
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

## M1

- [ ] **Memory use on big files looks high.** With the 1 GB file open,
  Activity Monitor shows about 1.3 GB, but most of that is the file's own
  pages, which macOS can drop at any time. geisty's own memory is the row index
  (8 bytes a row, 124 MB for 15.5M rows); it could be halved later.
- [ ] **Header detection is a heuristic.** A first row of distinct text names
  counts as a header unless the columns below argue otherwise, because
  programmers' CSVs almost always have one. `:set noheader` fixes a wrong
  guess. The header row is row 1 and is pinned; the cursor can go onto it.
- [ ] **Semicolon files with decimal commas** (`1,5;2,3`) are detected as
  semicolon-separated when they have a header row; without one, the comma can
  win. `++delim=;` (with `:e`, M6) will be the way to override it.
- [ ] **Windows-1252 is assumed for any non-UTF-8 file.** Other encodings
  (UTF-16, Shift-JIS) say "not supported" or show wrong characters.
- [ ] **`w`/`b`/`e` follow vim's word motions** over runs of non-empty
  cells, and `{`/`}` follow Excel's Ctrl+Up/Down. Ctrl+Right in Excel stops
  at both ends of a run, which here is `e` then `w`. Playtest these.
- [ ] **`$` still goes to the sheet's last column**, not the last non-empty
  cell in the row.
- [ ] **Emoji draw in grey**, because the glyph atlas holds coverage only. A
  colour atlas for emoji is a separate texture.
- [ ] **Combining characters are drawn one by one**, so a letter followed by
  a separate accent mark may not combine correctly. Proper text shaping comes
  with cell editing.
- [ ] **CJK characters are wider than a column's character count expects**,
  so CJK-heavy columns size a little too narrow.
- [ ] **Column widths come from the first 200 rows**, between 3 and 40
  characters. Resizing columns by hand comes with formatting (M5).
- [ ] **`{`/`}` before the background pass finishes** check at most
  100,000 cells one by one, and stop there instead of stalling.
- [ ] **Loading runs on a plain named thread** (`geisty-load`), a stand-in for
  M2's engine thread. Reading from a pipe can block it indefinitely, which is
  why it isn't on the rayon pool.
- [ ] **`geisty` with no file shows the demo data.** `--wait` and reusing a
  running instance are M6.

## M2

- [ ] **`d` with a sideways motion clears cells instead of shifting the row
  left** (`x`, `dw`, `d$`, visual `d`). Shifting would misalign every
  column after the cells. Deleting whole rows and columns does shift.
- [ ] **`ddp` doesn't swap rows**, because, as decided, `p` puts the
  clipboard and deletes don't touch it. `"1p` puts the deleted row;
  `:set clipboard=` gives plain vim behaviour.
- [ ] **`v` and Ctrl-v both select a rectangle.** A cell-wise "reading
  order" selection across rows makes little sense in a grid.
- [ ] **Enter and Tab after an edit may step one past the last row or
  column**, so you can keep typing a new row or column. Other motions stay
  inside the data.
- [ ] **One command copies, clears or fills at most 1,000,000 cells**
  (`yG` on a big file says so). Deleting whole rows or columns has no limit
  but past that size doesn't keep them in a register. Lifting this needs
  registers that point into the file instead of copying it.
- [ ] **`.` repeats normal-mode changes only.** Changes made in visual mode
  aren't repeated.
- [ ] **Not done yet:** `/` search, `A`/`I` on the grid, `:yank md|csv|json`,
  a formula bar, a line break inside a cell while editing, and undo inside
  the cell editor (undo after leaving it works). The undo history isn't saved
  to disk yet (M4).
- [ ] **Pasting text from other apps:** text with tabs splits into cells.
  Anything else becomes one cell per line, so commas in prose don't split.
- [ ] **`geisty` with no file opens an empty sheet** (as `vim` does), and a
  file that doesn't exist opens empty and is created by `:w`. The demo is
  gone from the app; the generated sheet is still used by the benchmarks.
- [ ] **Closing the window or Cmd-Q with unsaved changes is refused** with
  a status-line message, rather than a dialog.
- [ ] **Column widths are measured again only when columns are added or
  removed**, not when a cell gets longer.
- [ ] **I couldn't drive the window with keys**: the screen-control
  permission prompt wasn't answered, so editing in the real window hasn't
  been tried. It is covered by headless keystroke tests, and the window
  renders.

## M3

- [x] **Empty counts as 0** (decided): `empty + 1` is 1, `upper(empty)` is
  `""`, `empty < 1` is true. `sum`, `avg` and the other folds skip empty
  cells, so `avg` averages only the filled ones. A formula that is just a
  reference to an empty cell (`=A9`) shows empty, not 0.
- [x] **Relative and absolute references** (decided): `A1` moves when a
  yanked formula is put elsewhere; `$` pins. Putting after a delete (`dd`
  then `"1p`) doesn't move references, like a cut. A reference moved off the
  sheet becomes `#REF`, which can also be typed.
- [ ] **In column formulas `A1` is a fixed cell.** There is no "previous
  row" reference yet, so running totals need a later feature.
- [ ] **A cell formula reads its own cell as empty**, so `=sum(price)` typed
  into the price column totals the other rows instead of being a cycle.
- [ ] **Cell formulas use a tree-walking evaluator**, not the planned
  bytecode VM. Measure before building the VM.
- [ ] **Formulas are lost when saving to CSV**: `:w` writes their values and
  says how many. They survive in the `.geisty` format (M4), and geisty
  restores them from the undo history when it reopens a CSV it saved.
- [ ] **One edit under a whole-column `sum` over 15.5M rows takes 6.9 ms**,
  over the 1 ms budget (the sum is recomputed). Incremental sums would fix
  it; edits that `sum` doesn't read stay at about 0.01 ms.
- [ ] **Rows as wide as the file, or new rows, are written at full width**
  after a column is added (`b,10,` rather than `b,10`). Shorter, ragged rows
  keep their length.
- [ ] **Cells under a column formula can't be typed over**: `i` says which
  formula computes them, and `x`, puts and clears skip them silently.
- [ ] **Copying gives other apps values, and puts inside geisty keep
  formulas.** Text pasted from another app that starts with `=` becomes a
  formula.
- [ ] **Text in the file that starts with `=` stays text**, and edits as
  `'=...`.
- [ ] **Column resizing is still in M5** (`=` fits, `<`/`>` resize). Asked
  whether to pull it into M3; no answer yet.
- [ ] **Not done yet:** sheet references (`orders.price`), `:flatten`, and
  a formula bar. `:col name` shows a column's formula in the status line.

## M4

- [ ] **`.geisty` keeps cell text exactly**, not as typed numbers: `007`
  and `1.50` stay text. Numbers that format back to their own text are
  stored as numbers. This keeps byte-exact CSV export from `.geisty`.
- [ ] **Formula cells are stored empty** with their formulas by position;
  their values come from recalculating on open (a column formula over 15.5M
  rows takes about 0.2 s the first time).
- [ ] **A damaged chunk reads as empty** (and is counted), rather than the
  file failing to open. Nothing tells the user yet.
- [ ] **CSV exported from a `.geisty` file writes every row at the sheet's
  width** (`0,,`): `.geisty` doesn't keep the ragged row lengths a CSV had.
- [ ] **Reopening a CSV geisty saved brings its formulas back** from the
  undo history, while the file itself has only their values. Without this,
  undo would replay edits against values instead of formulas. Opening the
  CSV elsewhere still shows values only.
- [ ] **No history is kept for a CSV whose sheet has column formulas**: the
  file can't hold the cells they hide. `.geisty` keeps it.
- [ ] **The undo file is rewritten whole on each save**, not appended as
  planned. It is small (51 kB after deleting 1000 rows of the 1 GB file).
  Undo files are never pruned, like vim's.
- [ ] **Deleting or inserting rows near the top makes the next `.geisty`
  save recompress every chunk** (about 5 s for 1 GB rather than 0.5 s),
  because chunks no longer start at multiples of 4096 rows. Re-slicing
  decoded chunks would fix it.
- [ ] **CSV to `.geisty` takes 3.3–5 s for 1 GB**, CPU-bound on checking
  every cell's text, against the "at disk speed" budget.
- [ ] **Fixed on the way:** deleting the last column of a CSV left it in
  untouched rows (`a,b,c` was written back unchanged).
- [ ] **Saving copies the cells map and undo tree on the main thread**, like
  the snapshot does. It grows with edits, not with the file.

## Measured (M4, M2 MacBook, release build)

Measured with `cargo run --release -p geisty-core --example native` on the
1 GB, 15.5M-row file, under some background load (numbers vary by about 2x):

- CSV (1074 MB) to `.geisty` (327 MB): **3.3–5.2 s**.
- Opening the `.geisty` file: **0.8–1.1 ms**. First cell from the middle:
  **0.3 ms**. A screen of cells after that: **1 ms**.
- Saving `.geisty` again, untouched: **0.35–0.43 s**. After one edit:
  **0.49–0.75 s**. With two formula columns added: **0.64–0.96 s**.
  After deleting 1000 rows near the top: **4.9–5.9 s** (see above).
- Column formula over the stored columns: **175–215 ms** the first time,
  **28–55 ms** after that.
- Keeping the undo history: **35–42 ms** (hashing the 327 MB file), encoding
  **at most 5 ms**. Finding it again on opening: **36 ms**.

## Measured (M3, M2 MacBook, release build)

Measured with `cargo run --release -p geisty-core --example formula` on the
1 GB, 15.5M-row file:

- `:col total = price * qty`: **0.5–0.75 s** the first time (most of it
  parsing the two file columns), then **27–93 ms** to recompute.
- Text concatenation column, first time: about **950 ms**.
- Editing one `qty` and updating `total`: **1.1 ms**.
- Adding `=sum(total)`: **22 ms**; then editing a `qty`: **6.9 ms**.
- An edit nothing reads: **0.01 ms**.
- In the window: `:col double = amount * 2`, a typed `=sum(amount)` and `:w`
  all worked; the file came back with values and the message about formulas.

## Measured (M0, M2 MacBook, release build)

- Building a full 4K frame's instance lists, 5M rows deep: **45 µs**,
  about 0.6% of the 8 ms frame budget (`cargo bench --bench scene`).
  With text spill added: **49 µs** (+8%, including the longer phrases in the
  sample data).
- Idle CPU: **0.0%** (the display link pauses when nothing changed).
- Memory: about 78 MB resident with the window open.

## Measured (M1, M2 MacBook, release build)

- Finding rows: **16.7 GB/s**; reading every row for the summary:
  **3.9 GB/s** (`cargo bench -p geisty-core --bench csv`, 100 MB in memory).
- Opening a 1 GB, 15.5M-row CSV from disk (`cargo run --release -p
  geisty-core --example load`): rows found in **68 ms** with the file in
  the OS cache and **251 ms** without; every row read in **336 ms**.
- In the app, from the window appearing to everything loaded:
  **363 ms** with the file cached, **1.2 s** cold. The sheet can be
  scrolled before the second half of that.
- Building a 4K frame with a pinned header row: about 50 µs (bench).

## Measured (M2, M2 MacBook, release build)

- Saving the 1 GB, 15.5M-row file after a one-cell edit
  (`cargo run --release -p geisty-core --example save -- in.csv out.csv`):
  **1.2 s**, the same as `cp` plus `sync` of that file (1.0–1.3 s), so saves
  run at disk speed. They run on a background thread, so typing never waits.
  Before copying untouched rows in stretches it took 2.4 s.
- Every row except the edited one came out byte-identical.
- Building a 4K frame: 87 µs, the same as M1's code on the same day (the
  machine measured 51 µs for both on an earlier day).
- In the window (tested by keystrokes): after `u` the cursor goes to column A
  of the restored row, not the column it was on. Close to vim; revisit if it
  feels wrong.
