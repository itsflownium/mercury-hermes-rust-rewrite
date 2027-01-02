fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Nothing looks up names in the finished program. Size-optimized builds share generic code
    // between crates, which otherwise leaves every shared name in the executable.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-exported_symbols_list,/dev/null");
    }
}
