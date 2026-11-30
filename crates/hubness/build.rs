//! Bakes the target triple into the binary: `hubness update` downloads the release archive
//! for exactly this target.

fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rustc-env=HUBNESS_TARGET={target}");
    println!("cargo:rerun-if-changed=build.rs");
}
