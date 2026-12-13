fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/screen_macos.m");
        cc::Build::new().file("src/screen_macos.m").flag("-fobjc-arc").compile("suflyor_macos_screen");
        for framework in ["Cocoa", "ScreenCaptureKit", "CoreGraphics"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    // The prebuilt ONNX Runtime for Windows always links DirectML, which we never use (CPU only):
    // delay-loaded, the 18 MB DLL need not ship.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:DirectML.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        // The test harness of the bin has no ONNX imports: no warning about an unused delay-load.
        println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
    }
}
