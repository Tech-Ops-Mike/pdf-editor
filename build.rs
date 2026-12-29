//! Puts the icon and version details into the Windows program file.
use std::process::Command;
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("app.res.o");
    // Only available with the GNU toolchain; without it the program just lacks an icon.
    for tool in ["x86_64-w64-mingw32-windres", "windres"] {
        if Command::new(tool).args(["assets/app.rc", "-O", "coff", "-o"]).arg(&out).status().is_ok_and(|s| s.success()) {
            println!("cargo:rustc-link-arg-bins={}", out.display());
            return;
        }
    }
}
