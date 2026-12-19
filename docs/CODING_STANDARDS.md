# Coding standards

These are enforced by tooling where possible; the rest are enforced in review.
Read [PERFORMANCE.md](PERFORMANCE.md) too, because performance rules are coding
rules here.

## Tooling (must pass before merging)

- **Formatting:** `cargo fmt --all` with the settings in `rustfmt.toml`.
  Don't hand-format around rustfmt.
- **Lints:** `cargo lint`, which is clippy with `-D warnings`. The lint set
  lives in `[workspace.lints]` in the root `Cargo.toml`, and every crate opts
  in with `[lints] workspace = true`.
- **Tests:** `cargo test --workspace`.
- **Docs:** `cargo doc --workspace --no-deps` must build with no warnings.
- **Supply chain:** `cargo deny check` (licences, advisories, duplicates).
- **Toolchain:** pinned in `rust-toolchain.toml`. Bumping it is its own PR,
  fixing any new lints.
- **Git hooks:** enable them once with `git config core.hooksPath .githooks`.
  pre-commit runs fmt and clippy. pre-push is the full gate, because there
  is no remote CI: fmt, clippy, tests, docs, a benchmark smoke run, and
  `cargo deny check` when cargo-deny is installed.

### Suppressing a lint

- **How:** use `#[expect(clippy::lint_name, reason = "why this is fine here")]`.
  Never use `#[allow]` (clippy enforces this), because `expect` warns once the
  suppression is no longer needed.
- **Scope:** suppress at the smallest scope possible, never crate-wide, unless
  the reason applies to every line of the crate.

## Crate boundaries

- **Dependency direction:** `geisty` → `geisty-gui` → `geisty-vim` →
  `geisty-core`, and never the other way. See
  [ARCHITECTURE.md](ARCHITECTURE.md).
- **Apple APIs:** only `geisty-gui` may use `objc2` or other Apple framework
  crates.
- **Testability:** `geisty-core` and `geisty-vim` must be testable with no
  window, no GPU and no filesystem beyond temp dirs.
- **Shared dependencies:** add them once in `[workspace.dependencies]` and
  reference them with `dep.workspace = true`.

## Dependencies

- **Adding one:** every new dependency needs a reason in the PR (what it saves
  us versus writing it ourselves) and must pass `cargo deny check`.
- **Preferred:** small, focused crates with few dependencies of their own.
- **Avoid:** heavy frameworks, async runtimes (geisty has no async I/O needs),
  and crates that pull in a second copy of something we already depend on.
- **Features:** turn off default features you don't use.

## Error handling

- **Libraries:** return typed errors (`thiserror`-style enums) from library
  crates. Don't put `anyhow` in `geisty-core` or `geisty-vim`; it's fine in the
  `geisty` binary.
- **No `unwrap()` outside tests:** use `?`, or
  `expect("reason this cannot fail")` when it really is impossible.
- **Panics are bugs:** a panic must never be the way user input is handled. Bad
  CSV, bad formulas and bad files become errors the user sees, such as `#ERR`
  cells or messages on the status line.
- **Formula errors are values** (`#DIV0`, `#REF`, `#CYCLE`, ...), not Rust
  errors.
- **Never lose user data:** the engine thread catches panics, attempts an
  emergency save, and reports the error.

## Naming and style

- **Use the domain language:** sheet, cell, column, row, chunk, buffer, window,
  motion, operator, register. Use the same word for the same thing everywhere.
- **Coordinates:** use 0-based `u32` row and column indices internally, in the
  newtypes `Row(u32)` and `Col(u32)`, never bare integers. Convert to
  1-based/A1 notation only at the user-facing edge.
- **Newtypes and enums over primitives:** wrap ids and indices in newtypes, and
  use enums with variants instead of boolean flags in public APIs.
- **Functions:** keep them short (clippy caps at 80 lines). Split by meaning,
  not just by size.
- **Visibility:** no `pub` that isn't needed. Prefer `pub(crate)`.

## Documentation

- **Public items:** every public item has a doc comment (`missing_docs` is on)
  saying what it does and any performance characteristics that matter
  (allocations, complexity, threading).
- **Module docs:** each module starts with `//!` explaining why it exists and
  how it fits the architecture.
- **Comments explain why, not what.** Delete comments that only restate the
  code.
- **Unsafe:** every `unsafe` block has a `// SAFETY:` comment saying which
  invariant makes it sound.

## Testing

Write tests **alongside each feature, in the same change**, never as a batch at
the end. A feature isn't done until it has tests that pin down its behaviour.

- **Asserting tests:** every behaviour gets tests that assert concrete
  expected values. Bug fixes start with a failing test that reproduces the bug.
- **Vim behaviour:** use headless keystroke tests, like
  `assert_keys(start_grid, "dj.u", expected_grid)`. These tests are the
  specification of the keymap.
- **CSV:** fixtures live in `tests/fixtures/` (marked binary in
  `.gitattributes`). Every fixture must round-trip byte-for-byte. Add a fixture
  for every real-world CSV that once broke us.
- **Formulas:** write unit tests per function, plus property tests that
  incremental recalculation equals a full naive recalculation after random
  edits.
- **`.geisty` format:** keep a checked-in fixture file from every format
  version, and test that each one loads and migrates.
- **Parsers:** fuzz the CSV, formula and `.geisty` parsers with `cargo fuzz`.
- **Benchmarks:** each performance budget has a benchmark (see
  [PERFORMANCE.md](PERFORMANCE.md)).
- **Test names:** a test's name says the behaviour, like
  `dd_on_last_row_moves_cursor_up`, not `test_delete_3`.

## Commits and PRs

- **Small and focused:** one concern per PR. A refactor goes in its own PR,
  separate from behaviour changes.
- **Commit messages:** use the imperative mood ("Add CSV dialect sniffing"),
  explain why in the body, and keep the first line under 72 characters.
- **Performance-related PRs:** include before and after benchmark numbers.
- **Architecture changes:** update `docs/ARCHITECTURE.md` in the same PR.
