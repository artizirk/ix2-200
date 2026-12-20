use std::env;
use std::path::PathBuf;

fn main() {
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if arch == "arm" {
        let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let libdir = env::var("IX2_CRYPTO_LIBDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                manifest
                    .parent()
                    .expect("project has a parent directory")
                    .join("buildroot/output/host/arm-buildroot-linux-musleabi/sysroot/usr/lib")
            });
        println!("cargo:rustc-link-search=native={}", libdir.display());
        println!("cargo:rustc-link-lib=static=crypto");
        println!("cargo:rerun-if-env-changed=IX2_CRYPTO_LIBDIR");
    } else {
        println!("cargo:rustc-link-lib=dylib=crypto");
    }
}
