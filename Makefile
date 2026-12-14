MSRV ?= 1.90.0
UNAME_S := $(shell uname -s)
CC ?= clang
CXX ?= clang++
CBINDGEN ?= cbindgen
PUBLISH_CRATES := liquidation-core liquidation-backstop liquidation-analytics liquidation-rs liquidation-ffi
PY_VENV ?= liquidation-py/.venv

FFI_CRATE := liquidation-ffi
FFI_HEADER := $(FFI_CRATE)/include/liquidation.h
FFI_LIB := target/debug/libliquidation_ffi.a
PKG_CONFIG_DIR := target/pkgconfig
PKG_CONFIG_RELEASE_DIR := target/pkgconfig-release

ifeq ($(UNAME_S),Linux)
	FFI_LINK_FLAGS := -lpthread -ldl -lm
else
	FFI_LINK_FLAGS :=
endif

.PHONY: all fmt clippy msrv feature-matrix test release doc alloc-test hygiene package-check bench throughput ffi-header ffi-header-check c-test cpp-test pkg-config-check py-test go-test go-bench pre-push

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
	cargo test --locked --workspace --exclude liquidation-examples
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
	pat_private='(^|/)\.(docs|doc|issues)(/|$$)'; \
	for pkg in $(PUBLISH_CRATES); do \
		list=$$(cargo package --locked --list --allow-dirty -p "$$pkg"); \
		if ! printf '%s\n' "$$list" | grep -qx "LICENSE"; then \
			echo "ERROR: LICENSE missing from package tarball for $$pkg" >&2; \
			exit 1; \
		fi; \
		if printf '%s\n' "$$list" | grep -Eq "$$pat_private"; then \
			echo "ERROR: private planning directory included in package tarball for $$pkg" >&2; \
			exit 1; \
		fi; \
		echo "package-check OK: $$pkg"; \
	done

bench:
	cargo bench --locked --workspace --all-features --no-run

throughput:
	cargo bench --locked -p liquidation-rs --bench throughput_bench --all-features

ffi-header:
	$(CBINDGEN) --config $(FFI_CRATE)/cbindgen.toml --crate $(FFI_CRATE) --output $(FFI_HEADER)

ffi-header-check:
	@tmp=$$(mktemp); \
	trap 'rm -f "$$tmp"' EXIT; \
	$(CBINDGEN) --config $(FFI_CRATE)/cbindgen.toml --crate $(FFI_CRATE) --output "$$tmp"; \
	diff -u $(FFI_HEADER) "$$tmp"

c-test:
	cargo build --locked -p $(FFI_CRATE)
	$(CC) -std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined \
		-I$(FFI_CRATE)/include \
		$(FFI_CRATE)/tests/c/test_abi.c \
		$(FFI_LIB) $(FFI_LINK_FLAGS) -o target/c_test_abi
	./target/c_test_abi
ifeq ($(UNAME_S),Darwin)
	ln -sf libliquidation_ffi.dylib target/debug/libliquidation_ffi.0.1.dylib
else ifeq ($(UNAME_S),Linux)
	ln -sf libliquidation_ffi.so target/debug/libliquidation_ffi.so.0.1
endif
	$(CC) -std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined \
		-I$(FFI_CRATE)/include \
		$(FFI_CRATE)/tests/c/test_abi.c \
		-Ltarget/debug -Wl,-rpath,target/debug -lliquidation_ffi $(FFI_LINK_FLAGS) -o target/c_test_abi_shared
	./target/c_test_abi_shared

cpp-test:
	cargo build --locked -p $(FFI_CRATE)
	$(CXX) -std=c++20 -fno-exceptions -fno-rtti -Wall -Wextra -Wpedantic -Werror -fsanitize=address,undefined \
		-I$(FFI_CRATE)/include -Iliquidation-cpp/include \
		liquidation-cpp/tests/test_cpp.cpp \
		$(FFI_LIB) $(FFI_LINK_FLAGS) -o target/cpp_test
	./target/cpp_test

pkg-config-check:
	cargo build --locked -p $(FFI_CRATE)
	@ver=$$(cargo pkgid -p $(FFI_CRATE) | sed -E 's/.*[#@]//'); \
	tmp_dir=$$(mktemp -d); \
	trap 'rm -rf "$$tmp_dir"' EXIT; \
	mkdir -p "$$tmp_dir/lib"; \
	cp $(FFI_LIB) "$$tmp_dir/lib/"; \
	sed -e "s|@PREFIX@|$$(pwd)|g" \
		-e "s|@LIBDIR@|$$tmp_dir/lib|g" \
		-e "s|@INCLUDEDIR@|$$(pwd)/$(FFI_CRATE)/include|g" \
		-e "s|@VERSION@|$$ver|g" \
		-e "s|@LIBS_PRIVATE@|$(FFI_LINK_FLAGS)|g" \
		$(FFI_CRATE)/liquidation_ffi.pc.in > "$$tmp_dir/liquidation_ffi.pc"; \
	PKG_CONFIG_PATH="$$tmp_dir" pkg-config --cflags --libs --static liquidation_ffi >/dev/null; \
	$(CC) -std=c11 -Wall -Wextra -Werror \
		$$(PKG_CONFIG_PATH="$$tmp_dir" pkg-config --cflags liquidation_ffi) \
		$(FFI_CRATE)/tests/c/test_abi.c \
		$$(PKG_CONFIG_PATH="$$tmp_dir" pkg-config --libs --static liquidation_ffi) \
		-o target/c_test_pkg_static; \
	./target/c_test_pkg_static

py-test:
	@if [ ! -d "$(PY_VENV)" ]; then \
		uv venv "$(PY_VENV)" --python 3.12; \
		uv pip install --python "$(PY_VENV)/bin/python" maturin pytest mypy; \
	fi
	VIRTUAL_ENV="$(abspath $(PY_VENV))" "$(PY_VENV)/bin/maturin" develop --release --manifest-path liquidation-py/Cargo.toml
	"$(PY_VENV)/bin/pytest" -v liquidation-py/tests/
	"$(PY_VENV)/bin/mypy" --python-version 3.12 liquidation-py/python/liquidation_rs liquidation-py/tests/

go-test:
	cargo build --locked -p $(FFI_CRATE)
ifeq ($(UNAME_S),Darwin)
	ln -sf libliquidation_ffi.dylib target/debug/libliquidation_ffi.0.1.dylib
else ifeq ($(UNAME_S),Linux)
	ln -sf libliquidation_ffi.so target/debug/libliquidation_ffi.so.0.1
endif
	@ver=$$(cargo pkgid -p $(FFI_CRATE) | sed -E 's/.*[#@]//'); \
	mkdir -p $(PKG_CONFIG_DIR); \
	sed -e "s|@PREFIX@|$(CURDIR)|g" \
		-e "s|@LIBDIR@|$(CURDIR)/target/debug|g" \
		-e "s|@INCLUDEDIR@|$(CURDIR)/$(FFI_CRATE)/include|g" \
		-e "s|@VERSION@|$$ver|g" \
		-e "s|@LIBS_PRIVATE@|$(FFI_LINK_FLAGS)|g" \
		$(FFI_CRATE)/liquidation_ffi.pc.in > $(PKG_CONFIG_DIR)/liquidation_ffi.pc
	cd liquidation-go && \
		PKG_CONFIG_PATH="$(CURDIR)/$(PKG_CONFIG_DIR)" \
		CGO_LDFLAGS="-Wl,-rpath,$(CURDIR)/target/debug" \
		GOEXPERIMENT=cgocheck2 \
		go test -v -race ./...

go-bench:
	cargo build --locked --release -p $(FFI_CRATE)
ifeq ($(UNAME_S),Darwin)
	ln -sf libliquidation_ffi.dylib target/release/libliquidation_ffi.0.1.dylib
else ifeq ($(UNAME_S),Linux)
	ln -sf libliquidation_ffi.so target/release/libliquidation_ffi.so.0.1
endif
	@ver=$$(cargo pkgid -p $(FFI_CRATE) | sed -E 's/.*[#@]//'); \
	mkdir -p $(PKG_CONFIG_RELEASE_DIR); \
	sed -e "s|@PREFIX@|$(CURDIR)|g" \
		-e "s|@LIBDIR@|$(CURDIR)/target/release|g" \
		-e "s|@INCLUDEDIR@|$(CURDIR)/$(FFI_CRATE)/include|g" \
		-e "s|@VERSION@|$$ver|g" \
		-e "s|@LIBS_PRIVATE@|$(FFI_LINK_FLAGS)|g" \
		$(FFI_CRATE)/liquidation_ffi.pc.in > $(PKG_CONFIG_RELEASE_DIR)/liquidation_ffi.pc
	cd liquidation-go && \
		PKG_CONFIG_PATH="$(CURDIR)/$(PKG_CONFIG_RELEASE_DIR)" \
		CGO_LDFLAGS="-Wl,-rpath,$(CURDIR)/target/release" \
		go test -run='^$$' -bench=. -benchmem ./...

pre-push: fmt clippy msrv feature-matrix test doc alloc-test ffi-header-check c-test cpp-test pkg-config-check go-test hygiene package-check bench
	@echo "All pre-push checks passed."
