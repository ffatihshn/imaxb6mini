//! Embeds the icon in the exe (GNU toolchain: windres).

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets");
    let out = format!("{}/icon.o", std::env::var("OUT_DIR").unwrap());
    let done = Command::new("windres")
        .args(["assets/app.rc", "-I", "assets", "-o", &out])
        .status()
        .is_ok_and(|s| s.success());
    if done {
        println!("cargo:rustc-link-arg-bins={out}");
    } else {
        println!("cargo:warning=windres not found, exe built without an icon");
    }
}
