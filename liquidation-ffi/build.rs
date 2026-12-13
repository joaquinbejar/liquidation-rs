//! Emits versioned SONAME / install_name linker flags for `libliquidation_ffi`.

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    // Matches `LIQ_ABI_MAJOR` and `LIQ_ABI_MINOR` in `src/lib.rs`.
    let major = 0u32;
    let minor = 1u32;

    if target_os == "linux" {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libliquidation_ffi.so.{major}.{minor}");
    } else if target_os == "macos" {
        println!(
            "cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libliquidation_ffi.{major}.{minor}.dylib"
        );
    }
    println!("cargo:rerun-if-changed=build.rs");
}
