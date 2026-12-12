# Contributing to `liquidation-rs`

Thank you for contributing to `liquidation-rs`! Please follow the workspace engineering rules in [rules/global_rules.md](rules/global_rules.md) before opening a pull request.

## Development Workflow

1. Create a focused feature or fix branch from `main`.
2. Keep changes strictly deterministic:
   - Never use floating-point arithmetic in `liquidation-core`, `liquidation-backstop`, or `liquidation-rs` (`float_arithmetic = "deny"`).
   - Keep `liquidation-analytics` deterministic (`libm` only, no `f64::mul_add`).
   - Preserve zero heap allocations on hot paths (`alloc-tests`).
3. Keep modules small and single-purpose, with full rustdoc (`missing_docs = "deny"`).
4. Add or update unit tests, integration tests (`liquidation-rs/tests/`), or examples (`examples/`) for any behavior change.
5. Add an entry under `## [Unreleased]` in [CHANGELOG.md](CHANGELOG.md).

## Verification Checklist

Run the full pre-push suite before submitting your PR:

```bash
make pre-push
```

Individual verification targets:

- `make fmt` — check Rust formatting (`cargo fmt --all -- --check`)
- `make clippy` — run Clippy across all workspace crates, targets, and features (plus `liquidation-rs --no-default-features`) with `-D warnings`
- `make msrv` — verify compilation on Rust MSRV (`1.90.0`)
- `make feature-matrix` — verify each crate across `--no-default-features`, feature subsets, and `--all-features`
- `make test` — run workspace `--all-features` tests plus `--no-default-features` tests on `liquidation-core`, `liquidation-backstop`, and `liquidation-rs`
- `make release` — run all workspace tests in `--release` mode (including closeout performance/stack-frame checks)
- `make doc` — build documentation with `RUSTDOCFLAGS="-D warnings"`
- `make alloc-test` — verify zero unexpected heap allocations in `alloc-tests`
- `make hygiene` — run `./scripts/check_public_hygiene.sh`
- `make package-check` — verify `cargo package --list` for all publishable crates includes `LICENSE` and contains no private files
- `make bench` — verify Criterion benchmarks compile cleanly (`--no-run`)

## Releasing to crates.io

Because the workspace crates depend on each other by version, publish crates strictly in topological dependency order:

1. `cargo publish -p liquidation-core`
2. `cargo publish -p liquidation-backstop` and `cargo publish -p liquidation-analytics` (after `liquidation-core` is indexed on crates.io)
3. `cargo publish -p liquidation-rs` (after `liquidation-core`, `liquidation-backstop`, and `liquidation-analytics` are indexed)

Note: `liquidation-examples` and `liquidation-alloc-tests` have `publish = false` and are never published.

## Pull Request Expectations

- Ensure all CI / `make pre-push` checks pass with zero warnings.
- Keep commits clean, atomic, and well-described.
- Never commit local planning artifacts or private working notes.
