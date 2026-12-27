//! Tells the linker what every build of the app gets, however it is built.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        // The DLLs the exe names are looked for in System32 only, and not beside it:
        // that can be the folder of downloads, where any page can put a file. For
        // those that are loaded later see `main`. `tools/release.py` checks this.
        println!("cargo::rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}
