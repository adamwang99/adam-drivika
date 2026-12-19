use std::path::PathBuf;
fn main() {
    println!("cargo:rerun-if-changed=assets/logo.ico");
    println!("cargo:rerun-if-changed=app.rc");
    let target = std::env::var("TARGET").unwrap_or_default();
    if !target.contains("windows") { return; }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res = out.join("app.res");
    // zig rc compiles the .rc (icon) offline; cargo-zigbuild puts zig on PATH.
    let ok = std::process::Command::new("zig")
        .args(["rc", "/fo"])
        .arg(&res)
        .arg("app.rc")
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok && res.exists() {
        println!("cargo:rustc-link-arg={}", res.display());
    } else {
        println!("cargo:warning=Could not embed logo.ico into the exe (zig rc unavailable); tray and favicon still use the logo.");
    }
}
