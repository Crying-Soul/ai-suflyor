fn main() {
    let shim = if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") { "native/shim_macos.c" } else { "native/shim.c" };
    println!("cargo:rerun-if-changed={shim}");
    println!("cargo:rerun-if-changed=native/include");
    cc::Build::new().file(shim).include("native/include").opt_level(2).warnings(false).compile("whisper_shim");
}
