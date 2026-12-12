.PHONY: fmt clippy test alloc-test doc bench throughput msrv pre-push

MSRV ?= 1.88.0

fmt:
	cargo fmt --check

clippy:
	cargo clippy --all-targets -- -D warnings
	cargo clippy --all-targets --all-features -- -D warnings

test:
	cargo test
	cargo test --all-features

alloc-test:
	cargo test --manifest-path alloc-tests/Cargo.toml --release

doc:
	cargo doc --no-deps

bench:
	cargo bench --bench core_bench

throughput:
	cargo bench --bench throughput_bench

msrv:
	cargo +$(MSRV) check --lib --locked
	cargo +$(MSRV) check --lib --all-features --locked

pre-push: fmt clippy msrv test alloc-test doc
	cargo bench --no-run
	cargo bench --all-features --no-run
