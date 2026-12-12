MSRV ?= 1.90.0

.PHONY: all fmt clippy msrv feature-matrix test release doc alloc-test hygiene bench throughput pre-push

all: fmt clippy test

fmt:
	cargo fmt --all -- --check

clippy:
	cargo clippy --workspace --all-targets --all-features -- -D warnings

msrv:
	cargo +$(MSRV) check --workspace --all-targets --all-features

feature-matrix:
	cargo check -p liquidation-core --no-default-features
	cargo check -p liquidation-core --all-features
	cargo check -p liquidation-backstop --no-default-features
	cargo check -p liquidation-backstop --all-features
	cargo check -p liquidation-analytics --no-default-features
	cargo check -p liquidation-analytics --all-features
	cargo check -p liquidation-rs --no-default-features
	cargo check -p liquidation-rs --features serde
	cargo check -p liquidation-rs --features analytics
	cargo check -p liquidation-rs --all-features
	cargo check -p liquidation-examples --all-features

test:
	cargo test --workspace --all-features

release:
	cargo test --release --workspace --all-features --no-fail-fast

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features

alloc-test:
	cargo test --manifest-path alloc-tests/Cargo.toml --release

hygiene:
	./scripts/check_public_hygiene.sh

bench:
	cargo bench --workspace --all-features --no-run

throughput:
	cargo bench -p liquidation-rs --bench throughput_bench --all-features

pre-push: fmt clippy msrv feature-matrix test doc alloc-test hygiene bench
	@echo "All pre-push checks passed."
