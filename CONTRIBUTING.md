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
- `make clippy` — run Clippy across all workspace crates, targets, and features with `-D warnings`
- `make msrv` — verify compilation on Rust MSRV (`1.90.0`)
- `make feature-matrix` — verify each crate across `--no-default-features`, feature subsets, and `--all-features`
- `make test` — run all workspace tests with `--all-features`
- `make release` — run all workspace tests in `--release` mode (including closeout performance/stack-frame checks)
- `make doc` — build documentation with `RUSTDOCFLAGS="-D warnings"`
- `make alloc-test` — verify zero unexpected heap allocations in `alloc-tests`
- `make hygiene` — run `./scripts/check_public_hygiene.sh`
- `make bench` — verify Criterion benchmarks compile cleanly (`--no-run`)

## Pull Request Expectations

- Ensure all CI / `make pre-push` checks pass with zero warnings.
- Keep commits clean, atomic, and well-described.
- Never commit local planning artifacts or private working notes.
