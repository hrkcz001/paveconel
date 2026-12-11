//! Embed the Common Controls v6 dependency and compile the application icon.
//!
//! The manifest is linked independently of the optional SDK icon compiler: native
//! subclass APIs require v6 even when a bare Cargo build cannot find `rc.exe`.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/paveconel.ico");
    println!("cargo:rerun-if-changed=paveconel.rc");
    println!("cargo:rerun-if-changed=assets/paveconel.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
            .join("assets/paveconel.manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    }

    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    let res = PathBuf::from(out_dir).join("paveconel.res");

    match Command::new("rc.exe")
        .arg("/nologo")
        .arg("/fo")
        .arg(&res)
        .arg("paveconel.rc")
        .status()
    {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg={}", res.display());
        }
        _ => println!("cargo:warning=rc.exe unavailable; building without the app icon"),
    }
}
