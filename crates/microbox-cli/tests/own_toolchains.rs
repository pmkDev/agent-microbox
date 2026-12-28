//! L1: a company adds its own toolchains by building its own microbox (ADR-0015), so a run of a
//! finished one still has no way to bring a bundle (INV-04). A project policy is covered by
//! `crates/microbox/tests/toolchains.rs`; here are the command line and the environment.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn no_option_names_a_bundle_a_list_of_bundles_or_a_signer() {
    // Every option of every command. `--toolchain` takes a name and an exact version, no image
    // (`cli.rs`). A new option belongs here only if it cannot bring a toolchain into a box.
    let (_, parser) = sources()
        .into_iter()
        .find(|(file, _)| file == "microbox-cli/src/args.rs")
        .unwrap();
    let options: BTreeSet<&str> = parser
        .split('"')
        .filter(|text| text.starts_with('-') && !text.contains(char::is_whitespace))
        .collect();
    assert_eq!(
        options.into_iter().collect::<Vec<_>>(),
        [
            "--all",
            "--base",
            "--dev-image",
            "--events-dir",
            "--help",
            "--image",
            "--json",
            "--keepassxc-db",
            "--packages",
            "--profile",
            "--secret-source",
            "--state-dir",
            "--task",
            "--toolchain",
            "--type",
            "-h",
        ]
    );
}

/// The source files of every crate, without their unit tests.
fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).unwrap() {
        let source = entry.unwrap().path().join("src");
        if source.is_dir() {
            walk(&source, &mut files);
        }
    }
    files
        .iter()
        .map(|file| {
            let text = fs::read_to_string(file).unwrap();
            // Unit tests are the last item of a file.
            let code = text.split("\n#[cfg(test)]\nmod ").next().unwrap();
            let name = file.strip_prefix(&crates).unwrap();
            (name.to_str().unwrap().to_owned(), code.to_owned())
        })
        .collect()
}

#[test]
fn the_environment_has_no_say_in_which_bundles_are_allowed() {
    // Every place that reads the environment, when microbox runs or when it is built:
    // what a child process keeps, the snapshot and the lookup of policy secrets in it, the state
    // directory, and whether this is CI. A new one belongs here only if it cannot bring a
    // toolchain into a box.
    let mut reads = Vec::new();
    for (file, code) in sources() {
        for line in code.lines().map(str::trim) {
            let reads_it = ["env::var", "env!(", "use std::env", "env::{", "env.get(", "env.take("]
                .iter()
                .any(|call| line.contains(call))
                // Cargo sets these itself.
                && !line.contains("env!(\"CARGO_");
            if reads_it && !line.starts_with("//") {
                reads.push(format!("{file}: {line}"));
            }
        }
    }
    reads.sort();
    assert_eq!(
        reads,
        [
            "microbox-cli/src/main.rs: ci: std::env::var_os(\"CI\").is_some(),",
            "microbox-cli/src/main.rs: let non_empty = |name| std::env::var_os(name).filter(|v| !v.is_empty());",
            "microbox/src/child_env.rs: .filter_map(|key| std::env::var_os(key).map(|value| (*key, value))),",
            "microbox/src/secrets.rs: let value = self.env.take(var).ok_or_else(|| SecretError::EnvMissing {",
            "microbox/src/secrets/env.rs: Self::from_vars(std::env::vars())",
        ]
    );
}
