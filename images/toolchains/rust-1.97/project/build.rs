//! Compiles `src/count.c` into a static library, as a crate with C code does.

use std::env;
use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=src/count.c");
    let out = env::var("OUT_DIR").unwrap();
    let object = Path::new(&out).join("count.o");
    let library = Path::new(&out).join("libcount.a");
    run(Command::new("cc")
        .args([
            "-O2",
            "-fPIC",
            "-Wall",
            "-Werror",
            "-c",
            "src/count.c",
            "-o",
        ])
        .arg(&object));
    run(Command::new("ar").arg("crs").args([&library, &object]));
    println!("cargo::rustc-link-search=native={out}");
    println!("cargo::rustc-link-lib=static=count");
}

fn run(command: &mut Command) {
    assert!(command.status().unwrap().success(), "{command:?} failed");
}
