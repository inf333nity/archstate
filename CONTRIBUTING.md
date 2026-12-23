# Contributing to archstate

Contributions, bug reports, and pull requests are welcome!

## Development Setup

Requirements:
- Rust **1.88+** (`rustfmt`, `clippy`)
- Linux (Arch Linux or derivative recommended for manual testing in a VM)

## Safety Rule for Testing

**Never run `archstate apply` against your host machine during development.**

- Use unit and integration tests (which run in isolated `tempfile::TempDir` environments via `RuntimeEnv`).
- For end-to-end manual testing of `apply`, always use a disposable VM (e.g. Arch Linux / CachyOS in QEMU/KVM) or `archstate apply --dry-run`.

## Checks Before Opening a PR

Run the full check suite locally:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo doc --no-deps
cargo build --release
```

All pull requests must pass formatting, Clippy with `-D warnings`, and all unit + integration tests.
