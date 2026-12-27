//! L1: `.amp.toml`, with which AMP runs agents on this repository and checks their patches
//! (docs/amp.md). What its checks do in AMP's box is not something a test here can show; these
//! keep the file from falling behind the repository.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use microbox::{PinnedToolchains, Toolchain};
use serde::Deserialize;

/// The part of the file that these tests read. AMP refuses a mistake in the rest.
#[derive(Deserialize)]
struct Config {
    lockfiles: Vec<String>,
    toolchains: BTreeMap<String, String>,
    checks: BTreeMap<String, String>,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> String {
    fs::read_to_string(root().join(relative))
        .unwrap_or_else(|e| panic!("cannot read {relative}: {e}"))
}

fn config() -> Config {
    toml::from_str(&read(".amp.toml")).unwrap()
}

/// The lockfiles that AMP knows, below `dir`. The box has no git to ask, so this walks.
fn lockfiles(dir: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_str().unwrap();
        if entry.file_type().unwrap().is_dir() {
            // What git, a build or an installation put there, or another worktree.
            let not_own = [".git", "target", "node_modules", ".venv"].contains(&name);
            if !not_own && !path.join(".git").exists() {
                lockfiles(&path, found);
            }
        } else if ["Cargo.lock", "package-lock.json", "uv.lock"].contains(&name) {
            let path = path.strip_prefix(root()).unwrap();
            found.push(path.to_str().unwrap().to_owned());
        }
    }
}

#[test]
fn every_lockfile_is_named() {
    let mut named = config().lockfiles;
    named.sort();
    let mut found = Vec::new();
    lockfiles(&root(), &mut found);
    found.sort();
    assert_eq!(named, found);
}

#[test]
fn the_checks_are_the_commands_of_ci() {
    let workflow = read(".github/workflows/ci.yml");
    let (mut ci, mut directory) = (Vec::new(), String::new());
    for line in workflow.lines().map(str::trim_start) {
        // The next step starts at the root again.
        let line = line.strip_prefix("- ").map_or(line, |first| {
            directory.clear();
            first
        });
        if let Some(path) = line.strip_prefix("working-directory: ") {
            directory = format!("cd {path} && ");
        }
        let command = line.trim_start_matches("run: ");
        if command.starts_with("cargo ") && command != "cargo --version" {
            ci.push(format!("{directory}{command}"));
        }
    }
    let mut checks: Vec<String> = config().checks.into_values().collect();
    ci.sort_unstable();
    checks.sort_unstable();
    assert_eq!(checks, ci);
}

#[test]
fn every_toolchain_has_a_pinned_bundle() {
    // What a release offers comes from the same file: a version that is pinned here reaches AMP
    // with the next release (docs/amp.md).
    let pinned = PinnedToolchains::builtin().unwrap();
    let pinned: Vec<&Toolchain> = pinned.available().collect();
    let toolchains = config().toolchains;
    assert!(!toolchains.is_empty());
    for (name, version) in &toolchains {
        let toolchain = Toolchain::new(name, version).unwrap();
        assert!(
            pinned.contains(&&toolchain),
            "{name}@{version} has no bundle in images/toolchain-digests.json: {pinned:?}"
        );
    }
}

#[test]
fn rust_is_the_version_the_process_recorder_is_built_with() {
    let dockerfile = read("images/base/Dockerfile");
    let images: Vec<&str> = dockerfile
        .lines()
        .filter_map(|line| line.strip_prefix("FROM docker.io/library/rust:"))
        .collect();
    let [image] = images[..] else {
        panic!("expected one Rust image in images/base/Dockerfile: {images:?}");
    };
    let (version, _) = image.split_once('-').unwrap();
    assert_eq!(
        config().toolchains["rust"],
        version,
        "raise both together, once a bundle with the new version is released (docs/amp.md)"
    );
}
