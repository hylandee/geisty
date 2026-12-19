# geisty

geisty is a GPU-rendered spreadsheet for macOS with vim keybindings, written
from scratch in Rust. It is for programmers who get handed CSV data, change it
a bit, and pass it on. **Speed is the main feature.**

## Read before changing code

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): the decisions already made.
  Don't reopen them in code; propose changes in that file.
- [docs/PERFORMANCE.md](docs/PERFORMANCE.md): the performance budgets and hot-path
  rules. They are binding.
- [docs/CODING_STANDARDS.md](docs/CODING_STANDARDS.md): style, errors, tests,
  dependencies.

## Commands

```sh
cargo fmt --all                 # format
cargo lint                      # clippy, warnings are errors (alias in .cargo/config.toml)
cargo test --workspace          # tests
cargo bench                     # perf budgets (release profile)
cargo build --profile profiling # release speed + debug info, for Instruments/samply
cargo deny check                # licences/advisories (needs cargo-deny installed)
```

Before saying any task is done, run `cargo fmt --all`, `cargo lint` and
`cargo test --workspace`, and make sure all three pass.

## Non-negotiables

- **The main thread never blocks** on the engine, I/O or anything that grows
  with data size.
- **No per-cell allocation** in hot paths. Use columnar, chunked storage
  (4096 rows) and copy-on-write `Arc` chunks.
- **CSV round-trips byte-for-byte:** untouched cells and rows are written back
  exactly as they were read.
- **Tests come with every feature, in the same change.** Vim behaviour is
  specified with headless keystroke tests.
- **Only `geisty-gui` may touch Apple APIs** (`objc2`). `geisty-core` has no
  UI or platform dependencies.
- **Lints:** `#[expect(lint, reason = "...")]`, never `#[allow]`. No
  `unwrap()` outside tests, and every `unsafe` block gets a `// SAFETY:`
  comment.
- **Hashing and locks:** no std `HashMap`/`HashSet`/`Mutex` (clippy forbids
  them). Use `FxHashMap` and `parking_lot`, or avoid the lock entirely.
- **Performance claims need numbers:** benchmark or profile before and after.
