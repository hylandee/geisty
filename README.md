# geisty

Excel meets vim: a fast, GPU-rendered spreadsheet for macOS, written from scratch
in Rust, for programmers who need to change some CSV data and pass it on.

**Status:** pre-alpha. The repository is set up; work starts at milestone M0.

## Development

Requires macOS on Apple Silicon. The Rust toolchain is pinned in
`rust-toolchain.toml`, and `rustup` installs it automatically.

```sh
git config core.hooksPath .githooks   # once: fmt + clippy on commit, full gate on push (no remote CI)
cargo build
cargo lint                            # clippy, warnings are errors
cargo test --workspace
```

- [Architecture](docs/ARCHITECTURE.md)
- [Performance rules and budgets](docs/PERFORMANCE.md)
- [Coding standards](docs/CODING_STANDARDS.md)
