//! Link libquill.so and its runtime dependencies when targeting the tablet.
//!
//! Inputs (environment):
//! - `QUILL_LIB_DIR`: directory containing `libquill.so` built by quill's
//!   `build.sh`. Required to link on the device target.
//! - `QSGEPAPER_LIB_DIR`: directory containing `libqsgepaper.so` pulled from
//!   *your own* tablet. Defaults to `QUILL_LIB_DIR`. Never commit this file.
//!
//! Qt6Gui / Qt6Core / libstdc++ are resolved from the ferrari SDK sysroot by the
//! cross linker.

use std::env;

fn main() {
    println!("cargo:rerun-if-env-changed=QUILL_LIB_DIR");
    println!("cargo:rerun-if-env-changed=QSGEPAPER_LIB_DIR");

    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if os != "linux" || arch != "aarch64" {
        // Host builds (simulator, `cargo check`) never link quill.
        return;
    }

    let Ok(quill_dir) = env::var("QUILL_LIB_DIR") else {
        println!(
            "cargo:warning=QUILL_LIB_DIR is not set; libquill.so will not be linked. \
             Set it to the directory containing quill's build/libquill.so."
        );
        return;
    };
    let epaper_dir = env::var("QSGEPAPER_LIB_DIR").unwrap_or_else(|_| quill_dir.clone());

    println!("cargo:rustc-link-search=native={quill_dir}");
    if epaper_dir != quill_dir {
        println!("cargo:rustc-link-search=native={epaper_dir}");
    }
    // Order matters: quill must precede qsgepaper so its Qt constructor
    // observation is preemptible (see quill's build.sh).
    for lib in ["quill", "qsgepaper", "Qt6Gui", "Qt6Core", "stdc++", "dl"] {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }
}
