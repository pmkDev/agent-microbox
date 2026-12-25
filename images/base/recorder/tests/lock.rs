//! L1: the image is built with the same dependencies that CI tests, and held to the same rules
//! as the rest of the workspace.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::Path;

/// `name version checksum` of every package from a registry.
fn packages(lock: &str) -> BTreeSet<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(lock);
    let text = std::fs::read_to_string(path).unwrap();
    let value = |block: &str, key: &str| {
        let line = block.lines().find_map(|l| l.strip_prefix(key));
        line.map(|l| l.trim_start_matches(" = ").to_owned())
    };
    text.split("[[package]]")
        .filter_map(|block| {
            let checksum = value(block, "checksum")?;
            Some(format!(
                "{:?} {:?} {checksum}",
                value(block, "name"),
                value(block, "version")
            ))
        })
        .collect()
}

#[test]
fn the_images_lock_file_agrees_with_the_workspaces() {
    let image = packages("Cargo.lock");
    let workspace = packages("../../../Cargo.lock");
    assert!(image.len() > 10, "{image:?}");
    let other: Vec<_> = image.difference(&workspace).collect();
    assert!(
        other.is_empty(),
        "not in the workspace's Cargo.lock: {other:#?}\nTo repair: copy images/base/recorder \
         elsewhere, put the workspace's Cargo.lock into it and run `cargo metadata` there"
    );
}

#[test]
fn the_manifest_repeats_the_workspaces_settings() {
    let read = |path: &str| {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
    };
    // The lines of a table, in order of name.
    let table = |text: &str, name: &str| -> BTreeSet<String> {
        text.lines()
            .skip_while(|l| *l != name)
            .skip(1)
            .take_while(|l| !l.starts_with('['))
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_owned)
            .collect()
    };
    let (workspace, own) = (read("../../../Cargo.toml"), read("Cargo.toml"));
    for (shared, repeated) in [
        ("[workspace.package]", "[package]"),
        ("[workspace.lints.rust]", "[lints.rust]"),
        ("[workspace.lints.clippy]", "[lints.clippy]"),
    ] {
        let mut shared = table(&workspace, shared);
        // The recorder is released with the base image, not with the CLI: its version is its own.
        shared.retain(|l| !l.starts_with("version = "));
        assert!(!shared.is_empty());
        let missing: Vec<_> = shared.difference(&table(&own, repeated)).cloned().collect();
        assert!(missing.is_empty(), "{repeated} lacks {missing:?}");
    }
}
