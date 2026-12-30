//! L1: one microsandbox version everywhere (INV-03, ADR-0002). The SDK, its crates in the lock
//! file and the runtime that the workflows and `install.sh` install are all the version that preflight demands.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use microbox::PINNED_RUNTIME_VERSION;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The text between the first two double quotes of `line`.
fn quoted(line: &str) -> &str {
    line.split('"').nth(1).unwrap_or(line)
}

/// What a workflow installs: every line that sets `MSB_VERSION`, as `(line, version)`.
fn workflow_pins(text: &str) -> Vec<(usize, &str)> {
    (1..)
        .zip(text.lines())
        .filter(|(_, l)| l.trim_start().starts_with("MSB_VERSION:"))
        .map(|(n, l)| (n, quoted(l)))
        .collect()
}

/// What `install.sh` installs.
fn installer_pins(text: &str) -> Vec<(usize, &str)> {
    (1..)
        .zip(text.lines())
        .filter(|(_, l)| l.starts_with("runtime_version="))
        .map(|(n, l)| (n, quoted(l)))
        .collect()
}

/// The requirements on microsandbox crates in a `Cargo.toml`.
fn manifest_pins(text: &str) -> Vec<(usize, &str)> {
    (1..)
        .zip(text.lines())
        .filter(|(_, l)| l.starts_with("microsandbox"))
        .map(|(n, l)| (n, quoted(l)))
        .collect()
}

/// The microsandbox crates in a `Cargo.lock`, where the version follows the name.
fn lock_pins(text: &str) -> Vec<(usize, &str)> {
    let lines: Vec<&str> = text.lines().collect();
    (2..)
        .zip(lines.windows(2))
        .filter(|(_, pair)| {
            pair[0] == "name = \"microsandbox\"" || pair[0].starts_with("name = \"microsandbox-")
        })
        .map(|(n, pair)| (n, quoted(pair[1])))
        .collect()
}

/// The pins that are not `expected`, as `file:line: version`.
fn strays(file: &str, pins: &[(usize, &str)], expected: &str) -> Vec<String> {
    pins.iter()
        .filter(|(_, version)| *version != expected)
        .map(|(line, version)| format!("{file}:{line}: {version}"))
        .collect()
}

#[test]
fn a_pin_that_differs_is_found() {
    let workflow = "env:\n  MSB_VERSION: \"1.0.0\"\njobs:\n      MSB_VERSION: \"1.0.1\"\n";
    let pins = workflow_pins(workflow);
    assert_eq!(strays("w.yml", &pins, "1.0.0"), ["w.yml:4: 1.0.1"]);

    let installer = "# runtime_version\nruntime_version=\"1.0.1\"\n";
    let pins = installer_pins(installer);
    assert_eq!(strays("i.sh", &pins, "1.0.0"), ["i.sh:2: 1.0.1"]);

    let manifest = "microsandbox = { version = \"=1.0.0\" }\nmicrosandbox-image = \"1.0.0\"\n";
    let pins = manifest_pins(manifest);
    assert_eq!(
        strays("Cargo.toml", &pins, "=1.0.0"),
        ["Cargo.toml:2: 1.0.0"]
    );

    let lock = "name = \"microsandbox\"\nversion = \"1.0.0\"\n\
                name = \"microsandbox-image\"\nversion = \"1.0.1\"\n\
                name = \"other\"\nversion = \"3.0.0\"\n";
    let pins = lock_pins(lock);
    assert_eq!(
        strays("Cargo.lock", &pins, "1.0.0"),
        ["Cargo.lock:4: 1.0.1"]
    );
}

#[test]
fn every_microsandbox_pin_is_the_version_preflight_demands() {
    let mut found = Vec::new();

    let mut installs = 0;
    for entry in fs::read_dir(root().join(".github/workflows")).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        let pins = workflow_pins(&text);
        installs += pins.len();
        let name = path.file_name().unwrap().to_str().unwrap();
        found.extend(strays(name, &pins, PINNED_RUNTIME_VERSION));
    }
    assert!(installs > 0, "no workflow sets MSB_VERSION any more");

    let installer = "install/install.sh";
    let text = fs::read_to_string(root().join(installer)).unwrap();
    let pins = installer_pins(&text);
    assert_eq!(pins.len(), 1, "{installer} pins the runtime once");
    found.extend(strays(installer, &pins, PINNED_RUNTIME_VERSION));

    let manifest = "crates/microbox-microsandbox/Cargo.toml";
    let text = fs::read_to_string(root().join(manifest)).unwrap();
    let pins = manifest_pins(&text);
    assert!(!pins.is_empty(), "no microsandbox crate in {manifest}");
    let exact = format!("={PINNED_RUNTIME_VERSION}");
    found.extend(strays(manifest, &pins, &exact));

    let text = fs::read_to_string(root().join("Cargo.lock")).unwrap();
    let pins = lock_pins(&text);
    assert!(!pins.is_empty(), "no microsandbox crate in Cargo.lock");
    found.extend(strays("Cargo.lock", &pins, PINNED_RUNTIME_VERSION));

    assert!(
        found.is_empty(),
        "microsandbox is pinned to {PINNED_RUNTIME_VERSION} (PINNED_RUNTIME_VERSION), but: {found:#?}"
    );
}
