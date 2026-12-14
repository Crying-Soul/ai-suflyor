// The prebuilt ONNX Runtime uses Clang availability builtins. Rust links
// with -nodefaultlibs, so macOS needs the compiler runtime explicitly.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    println!("cargo:rerun-if-env-changed=PATH");
    let output = Command::new("xcrun").args(["clang", "-print-resource-dir"]).output().expect("run xcrun clang -print-resource-dir");
    assert!(output.status.success(), "xcrun clang -print-resource-dir failed");
    let resource_dir = String::from_utf8(output.stdout).expect("clang resource directory is UTF-8");
    let runtime_dir = PathBuf::from(resource_dir.trim()).join("lib/darwin");
    assert!(runtime_dir.join("libclang_rt.osx.a").is_file(), "clang macOS runtime archive is missing from {}", runtime_dir.display());
    println!("cargo:rustc-link-search=native={}", runtime_dir.display());
    println!("cargo:rustc-link-lib=static=clang_rt.osx");
}
