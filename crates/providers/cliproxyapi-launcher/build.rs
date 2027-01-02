fn main() {
    // Nothing looks up names in the finished program. Size-optimized builds share generic code
    // between crates, which otherwise leaves every shared name in the executable.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-exported_symbols_list,/dev/null");
    }
    if std::env::var_os("CARGO_FEATURE_DESKTOP").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // The desktop launcher's final link needs the Common Controls v6 manifest.
        println!("cargo:rustc-link-arg-bin=mercury-cliproxyapi-desktop=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=mercury-cliproxyapi-desktop=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }
}
