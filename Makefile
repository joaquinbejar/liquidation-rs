MSRV ?= 1.90.0
PUBLISH_CRATES := liquidation-core liquidation-backstop liquidation-analytics liquidation-rs

.PHONY: all fmt clippy msrv feature-matrix test release doc alloc-test hygiene package-check bench throughput pre-push

all: fmt clippy test

fmt:
	cargo fmt --all -- --check

clippy:
	cargo clippy --locked --workspace --exclude liquidation-examples --all-targets -- -D warnings
	cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
	cargo clippy --locked -p liquidation-rs --all-targets --no-default-features -- -D warnings

msrv:
	cargo +$(MSRV) check --locked --workspace --exclude liquidation-examples --all-targets
	cargo +$(MSRV) check --locked --workspace --all-targets --all-features

feature-matrix:
	cargo check --locked -p liquidation-core --no-default-features
	cargo check --locked -p liquidation-core --all-features
	cargo check --locked -p liquidation-backstop --no-default-features
	cargo check --locked -p liquidation-backstop --all-features
	cargo check --locked -p liquidation-analytics --no-default-features
	cargo check --locked -p liquidation-analytics --all-features
	cargo check --locked -p liquidation-rs --no-default-features
	cargo check --locked -p liquidation-rs --features serde
	cargo check --locked -p liquidation-rs --features analytics
	cargo check --locked -p liquidation-rs --all-features
	cargo check --locked -p liquidation-examples --all-features

test:
	cargo test --locked -p liquidation-core --no-default-features
	cargo test --locked -p liquidation-backstop --no-default-features
	cargo test --locked -p liquidation-rs --no-default-features
	cargo test --locked --workspace --exclude liquidation-examples --all-targets
	cargo test --locked --workspace --all-features

release:
	cargo test --locked --release --workspace --all-features --no-fail-fast

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --all-features

alloc-test:
	cargo test --locked --manifest-path alloc-tests/Cargo.toml --release

hygiene:
	./scripts/check_public_hygiene.sh

package-check:
	@set -eu; \
	private_dir=docs; \
	for pkg in $(PUBLISH_CRATES); do \
		list=$$(cargo package --locked --list --allow-dirty -p "$$pkg"); \
		if ! printf '%s\n' "$$list" | grep -qx "LICENSE"; then \
			echo "ERROR: LICENSE missing from package tarball for $$pkg" >&2; \
			exit 1; \
		fi; \
		if printf '%s\n' "$$list" | grep -Eq "^\.$${private_dir}|/\.$${private_dir}"; then \
			echo "ERROR: private planning directory included in package tarball for $$pkg" >&2; \
			exit 1; \
		fi; \
		echo "package-check OK: $$pkg"; \
	done

bench:
	cargo bench --locked --workspace --all-features --no-run

throughput:
	cargo bench --locked -p liquidation-rs --bench throughput_bench --all-features

pre-push: fmt clippy msrv feature-matrix test doc alloc-test hygiene package-check bench
	@echo "All pre-push checks passed."
