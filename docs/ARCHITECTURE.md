# geisty architecture

geisty is a spreadsheet with vim keybindings for programmers who get handed
CSV data, need to change it a bit, and pass it on. It runs on macOS only, draws
with the GPU, and speed is its main feature.

This file records **decisions**. Change a decision by editing this file in the
same PR as the code that implements the change.

## Product boundaries

- **For:** keyboard-driven programmers working with large or messy CSVs.
- **Not for:** Excel compatibility (no `.xlsx`, no Excel formula syntax),
  charts, pivot tables, or financial modelling.
- **Platform:** macOS on Apple Silicon only. No cross-platform layers.

## Crates

```
geisty (bin) ──► geisty-gui ──► geisty-vim ──► geisty-core
```

- **geisty-core**: workbook, cells, CSV and `.geisty` I/O, formula parser and
  evaluator, recalculation graph, undo tree. No UI or platform dependencies.
  Everything here can be tested and benchmarked headlessly.
- **geisty-vim**: the modal state machine. Turns key events into motions,
  operators and core commands. No rendering. Specified by keystroke tests.
- **geisty-gui**: AppKit window, Metal renderer and main-thread event loop,
  through the `objc2` crates. The only crate allowed to touch Apple APIs.
- **geisty**: command-line parsing and start-up.

Dependencies point one way only, as in the diagram. `geisty-core` must never
gain a dependency on `geisty-vim` or `geisty-gui`.

## Threading

- **Main thread:** AppKit, vim state, Metal rendering. It never blocks on the
  engine.
- **Engine thread:** owns the workbook and applies commands it receives over a
  channel.
- **Snapshots:** column data lives in `Arc`'d, copy-on-write chunks, so the
  renderer reads an immutable snapshot without taking a lock.
- **rayon pool:** bulk work (CSV parsing, sort, column formulas). Slow
  operations report progress and can be cancelled with Ctrl-C.

## Data model

- **Cells:** free-form, like a spreadsheet: any cell can hold any type (empty,
  number, text, bool, error, formula).
- **Storage:** by column. Each column has a dense typed vector for its most
  common type plus a sparse map for the cells that don't fit.
- **CSV values:** cells loaded from CSV keep their original raw text, so
  untouched cells are written back byte-for-byte.
- **Editing (M2):** a `Document` holds the opened file unchanged, plus the
  row order and column order (as runs of stable ids, so a 15M-row file with
  a few inserts is a handful of runs), a map of edited cells, and the undo
  tree. `:w` copies every untouched row's bytes, and within an edited row
  every untouched field's bytes, so a one-cell edit changes exactly that
  cell. Saves write a snapshot on a background thread to a temporary file,
  then rename it over the original.
- **Small files are copied, big ones mapped:** files up to 256 MiB are read
  into memory, so other programs changing them can't affect geisty. Bigger
  files are memory-mapped; if one is rewritten in place while open, geisty
  refuses to write it back.
- **How a CSV is held (M1):** the file is memory-mapped and indexed by the
  byte offset where each row starts (8 bytes per row), found in one parallel
  pass. A row is split into fields only when it is read, in practice the rows
  on screen. A background pass then records, per 4096-row chunk, which
  columns are empty, full or mixed: that gives the exact column count and lets
  `{`/`}` skip long runs. Typed columnar storage is built on top of this when
  editing (M2) and formulas (M3) need it, rather than copying every cell up
  front. (Decided after M1: keep the memory-mapped base.)
- **Header row:** a per-sheet flag, detected on import and toggled with
  `:set header` / `:set noheader`. A header row is pinned at the top, skipped
  by sort, filter and aggregates, and its names can be used in formulas.

## Files

- **CSV:** the delimiter, quote character, encoding, BOM, line endings and
  header are detected on open, with overrides such as `:e ++delim=; ++enc=latin1`.
  `:w` writes back to the file you opened, in the same dialect. Untouched rows
  are written byte-for-byte and rows with missing columns are kept as they are.
  Formulas are written as their values, with a warning.
- **`.geisty`:** our own binary format (layout in `geisty-core/src/store`).
  - Starts with a magic number and a **mandatory format version**, followed by
    a section table. A section marked required that a reader doesn't know
    makes it refuse the file; other unknown sections are skipped.
  - Each sheet is stored as typed column chunks of 4096 rows, each a
    `Chunk` compressed with zstd (level 1), with separate sections for
    formulas and view state (the cursor). The NaN-box tags are part of the
    format and must not change.
  - **Cells keep their text exactly:** a cell is stored as a number only if
    formatting the number gives its text back, so `007`, `1.50` and `1e3`
    stay text slots and come back byte for byte.
  - Formula cells are stored empty and their formulas by position. A column
    formula's column stores the cells it hides, which show again if the
    formula is removed.
  - Files are memory-mapped; chunks decompress on first use. A damaged chunk
    reads as empty and is counted, rather than failing the whole file.
  - Saving a `.geisty` file from one copies untouched chunks without
    recompressing them: rows still in place, no edited cells in that column
    chunk, not a formula column.
  - Older versions are upgraded by explicit migration code. A checked-in
    version 1 file (`tests/fixtures/v1.geisty`) must always open.
  - We do not derive the format with serde.
- **Undo history (undodir):** saving the document's own file also keeps its
  undo tree, in `~/Library/Application Support/geisty/undo/`, in a file named
  by a hash of the file's full path. The undo file holds the saved file's
  xxh3 hash and length; opening a file restores the history only if both
  match and nothing has been edited yet.
  - Ids are rebased onto the file as saved, and what the history read from
    the old file is stored with it: the text an undo goes back to, the cells
    of deleted rows and columns (at most 1M cells; past that the history is
    not kept, with a message), and for a CSV its formula cells, so the
    reopened sheet is exactly the state the history describes. A CSV whose
    sheet has column formulas keeps no history.
  - The undo file is rewritten whole on each save (not appended).
- **Format by extension:** `:w name.geisty` keeps everything, and
  `:w name.csv` writes values only.
- **Filters:** a filter is view state, so `:w` writes all rows. Use
  `:w ++visible out.csv` to write only the visible rows.

## Formulas

- **Cell formulas:** `=sum(B2:B9)`, for one-off and summary cells.
- **Column formulas:** `:col total = price * qty` is stored once per column and
  evaluated per row.
- **Syntax:** our own, designed for programmers:
  - lowercase function names
  - `==`, `!=`, `&&`, `||` and `!`
  - `"strings"`, joined with `..`
  - `A1` cell references and `A1:B9` ranges
  - column names written bare, or as `{first name}` when they contain spaces
  - references to other sheets in the same workbook as `orders.price`
  - built-in regex functions
- **Values:** empty, number, text, bool or error (`#DIV/0`, `#VALUE`, `#REF`,
  `#NAME`, `#CYCLE`, `#ARGS`, `#REGEX`, `#SYNTAX`, `#NUM`).
  - Empty counts as 0 in arithmetic and number functions, as `""` in text
    functions, and as the other side's zero in comparisons (as in Excel).
    Folds such as `sum`, `avg` and `count` skip it.
  - Text in arithmetic is `#VALUE`; CSV text never becomes a bool.
  - Chunks of values are 4096 `f64` slots. Anything that isn't a number is
    NaN-boxed: a tag for empty, bool, error, or text (an index into the
    chunk's own text arena). There is no allocation per cell.
- **References** are bound to row and column ids, so they follow sorts, moves
  and inserts, and become `#REF` when their target is deleted.
  - `A1` is relative and `$A$1`, `$A1`, `A$1` pin the column, the row or
    both, as in Excel. Putting a yanked formula elsewhere moves its relative
    parts by the distance (`yy3p` fills down). A put after a delete keeps
    references as they were, like a cut.
  - In a column formula, `A1` always means that cell; bare column names are
    the per-row references.
  - Formulas that don't parse are kept exactly as typed and show `#SYNTAX`.
- **Input:** a cell typed as `=...` is a formula; a leading `'` keeps the rest
  as text. Cells under a column formula can't be typed over.
- **Evaluation:**
  - Formulas are parsed into a typed AST, then bound to ids.
  - Column formulas run as vector kernels over 4096-row chunks in parallel on
    rayon. Parts that don't depend on the row are worked out once first.
  - Cell formulas are evaluated by walking the tree. (The plan said bytecode
    VM; a tree walk is simpler and cell formulas are few, so a VM can wait
    until a profile asks for one.)
  - A cell formula reads its own cell as empty, so `=sum(price)` inside the
    price column sums the others rather than being a cycle.
  - No JIT for now.
- **Recalculation:**
  - Runs off the main thread on a snapshot of the inputs (`RecalcJob`),
    one at a time; the main thread swaps the results in. `:w` waits for it.
  - The graph has one node per cell formula and per column formula, sorted
    topologically; whatever is left over is in a cycle and shows `#CYCLE`.
    It never hangs the app.
  - Changes propagate: a column formula recomputes only the chunks (or added
    rows) whose inputs changed, unless it reads outside its own row.
  - File columns are parsed into number chunks once, in parallel, and kept.
- **Lua (after v1):** an optional extension layer only, using mlua and LuaJIT.
  It covers user functions, commands and config. Formulas are never evaluated
  by Lua. Core keeps a function-registry seam so Lua can plug in.

## Vim model

- **Mapping:** a cell is a "character" and a row is a "line".
- **Moving:**
  - `hjkl`
  - A run of non-empty cells is a "word": `w` goes to the start of the next
    run in the row, `e` to the end of this or the next run, `b` to the start
    of this or the previous run.
  - `{`/`}` jump up/down a column exactly like Excel's Ctrl+Up/Down: to the
    far end of the run of data, or across a gap to the next data.
  - `0`, `^` (first non-empty cell), `$`, `gg`, `G`, `H`/`M`/`L`
  - `:N` goes to row N.
- **Whole rows and columns:** `dd`, `yy` and `cc` act on rows, and `dc` and
  `yc` act on columns.
- **Operators and motions (M2):** with a vertical motion (`dj`, `dG`, `d}`)
  an operator acts on whole rows. With a horizontal one (`dw`, `d$`, `x`) it
  acts on cells in the row, and `d` *clears* them rather than shifting the
  rest of the row left, which would misalign every column after them.
- **Put:** rows go below (`p`) or above (`P`), columns right or left, and
  cells overwrite from the cursor. In visual mode `p` replaces the selection;
  a single cell fills all of it.
- **Text objects:** `ir`/`ar` (row), `ic`/`ac` (column), `ip`/`ap` (block of
  connected data).
- **Visual modes:** `v` selects cells, `V` selects whole rows, `Ctrl-v`
  selects a rectangle.
- The mapping is provisional until playtesting, and every key can be remapped.
- **Cell editing has two levels:**
  - `i`/`a` start insert mode inside the cell.
  - The first Esc drops into vim normal mode on the cell's text.
  - The second Esc saves the cell and returns to the grid.
  - Enter saves and moves down, Tab saves and moves right, Ctrl-c cancels.
- **In v1:**
  - counts and `.` repeat
  - named, unnamed, yank and delete registers
  - the jump list
  - an undo tree: `u`, `Ctrl-r`, `g-`/`g+`, `:earlier`/`:later`
- **Not in v1:** macros and marks.
- **Clipboard:**
  - Copy and paste are first-class. Cmd-C, Cmd-X and Cmd-V work in every
    mode.
  - `y`/`p` use the system clipboard by default; `:set clipboard=` keeps them
    internal.
  - Deletes go to the delete register only (`"1`), so `ddp` puts what was
    last copied, not the deleted row; use `"1p` for that.
  - Copies are put on the clipboard as TSV.
  - `:yank md|csv|json` copies the selection as a markdown table, CSV or JSON.
- **Saved undo history:** kept in a vim-style undodir,
  `~/Library/Application Support/geisty/undo/`. Each file's history is matched
  by its path and a hash of its contents, and is thrown away if the file was
  changed outside geisty.

## Buffers, sheets, windows

- **Buffers:** each open file is a buffer (`:e`, `:ls`, `:b`).
- **Sheets:** a `.geisty` file holds many sheets and a CSV holds one.
  `gs`/`gS` move between sheets.
- **Splits:** `:sp`, `:vs` and `Ctrl-w`. Each window has its own cursor and
  scroll position.
- **References to other files** are deferred to a future "projects" feature;
  sheet references go through a source-resolver trait so other files can plug
  in later.

## Data commands (v1)

- `:sort price!, name` sorts by several keys without reordering ties; `!`
  means descending.
- `:filter expr` hides rows that don't match, and `:filter!` shows them again.
- `:g/expr/d` and `:v/expr/d` delete the rows that match or don't match.
- `:uniq` removes duplicate rows.
- `:split col ","` splits a column into new columns.
- `:flatten` turns a formula column into plain values.

Joins, pivots and shell pipes come later.

## Formatting (v1)

- Per-column number, percent and date display formats.
- Alignment and column widths.
- Frozen rows and columns.
- Per-cell text colour, background colour and bold.
- **Font:** SF Mono (the system monospaced font) by default, so digits line up.
- **Long text** spills right into empty neighbouring cells, hiding the grid
  lines it crosses, and stops at the next non-empty cell. Numbers never
  spill; they are clipped to their cell.

Formatting never changes stored values or CSV output.

## Launch and config

- `geisty file.csv` reuses a running instance, `cmd | geisty -` reads from a
  pipe, and `geisty --wait` blocks until the buffer is closed.
- Ships as a signed, notarised `.app` through Homebrew Cask.
- Config lives in `~/.config/geisty/config.toml` and is reloaded live. It
  covers font, theme, per-mode keymaps and defaults.

## Milestones

1. **M0:** AppKit window, Metal grid of synthetic data at 120 Hz, and the
   benchmark harness.
2. **M1:** parallel CSV loading, navigation and the header row: a fast CSV
   viewer.
3. **M2:** editing, operators, visual modes, registers, undo tree and a
   byte-exact `:w`: an everyday CSV editor.
4. **M3:** formulas, then column formulas, then recalculation.
5. **M4:** the `.geisty` format and saved undo history.
6. **M5:** data commands and formatting.
7. **M6:** buffers, sheets, splits and config.
8. **After v1:** Lua, projects, joins, pivots, shell pipes and conditional
   formatting.
