// SPDX-License-Identifier: GPL-3.0-or-later
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // MetalFX is optional at run time, and the simulator SDK does not have it.
    // The renderer's own link argument does not reach this cdylib.
    let target = std::env::var("TARGET").unwrap_or_default();
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "ios" && !target.contains("sim") && !target.starts_with("x86_64") {
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,MetalFX");
    }
}
