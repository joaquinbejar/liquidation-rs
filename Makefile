.PHONY: fmt clippy test alloc-test doc bench throughput pre-push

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

pre-push: fmt clippy test alloc-test doc
	cargo bench --no-run
	cargo bench --all-features --no-run
