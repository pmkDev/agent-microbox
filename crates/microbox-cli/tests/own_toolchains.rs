//! L1: a company adds its own toolchains by building its own microbox (ADR-0016), so a run of a
//! finished one still has no way to bring a bundle (INV-04). A project policy is covered by
//! `crates/microbox/tests/toolchains.rs`; here are the command line and the environment. The same
//! holds for agent bundles, which are compiled in (INV-06, ADR-0017).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn no_option_names_a_bundle_a_list_of_bundles_or_a_signer() {
    // Every option that the command line knows. `--toolchain` takes a name and an exact version,
    // no image (`cli.rs`). `--store` takes a directory, whose bundles pass the same checks against
    // the pins of this build (`image_store.rs`). A new option belongs here only if it cannot bring
    // a toolchain into a box, nor say what an agent bundle is or where it comes from (INV-06).
    let sources = sources();
    let options: BTreeSet<&str> = sources
        .iter()
        .filter(|(file, _)| file.starts_with("microbox-cli/"))
        .flat_map(|(_, code)| code.split('"'))
        .filter(|text| text.starts_with('-') && !text.contains(char::is_whitespace))
        .collect();
    assert_eq!(
        options.into_iter().collect::<Vec<_>>(),
        [
            // What follows it is the task of `microbox claude`, never an option.
            "--",
            "--all",
            "--base",
            "--check",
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
            "--stdin",
            "--store",
            "--task",
            "--toolchain",
            "--type",
            "--version",
            "--yes",
            "-h",
        ]
    );
}

/// The source files and build scripts of every crate, without their unit tests.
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
        let root = entry.unwrap().path();
        if root.join("src").is_dir() {
            walk(&root.join("src"), &mut files);
        }
        files.extend(Some(root.join("build.rs")).filter(|script| script.is_file()));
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
    // Every place that reads the environment, when microbox runs or when it is built: whether this
    // is CI, the state directory, where the boxes of an installation with its own runtime live
    // (never where that runtime is, ADR-0018), what a child process keeps, where the lock for
    // signature checks lies, whether the user turned the look for a newer release off, whose link
    // `microbox update` moves (never what it installs, ADR-0020), the snapshot in which policy
    // secrets are looked up (`env`, and `vars` inside it), where `secret-tool` finds the credential
    // store, whether the terminal can write over a line, and for `microbox claude` whether one of
    // the two keys is set.
    // A new one belongs here only if it cannot bring a toolchain into a box, nor say what an agent
    // bundle is or where it comes from (INV-06).
    let calls = [
        "env::var",
        "env::{",
        "usestd::env;",
        "env!(",
        "non_empty(",
        "env.get(",
        "env.take(",
        "self.vars",
    ];
    let mut reads = Vec::new();
    for (file, code) in sources() {
        let code: String = code
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.chars().filter(|c| !c.is_whitespace()))
            .collect();
        for call in calls {
            for (at, _) in code.match_indices(call) {
                let read = code[at..].split_inclusive(')').next().unwrap();
                // Cargo sets these itself.
                if !read.starts_with("env!(\"CARGO_") {
                    reads.push(format!("{file}: {read}"));
                }
            }
        }
    }
    reads.sort();
    assert_eq!(
        reads,
        [
            "microbox-cli/src/main.rs: env::var_os(\"CI\")",
            "microbox-cli/src/main.rs: env::var_os(\"HOME\")",
            "microbox-cli/src/main.rs: env::var_os(\"TERM\")",
            "microbox-cli/src/main.rs: env::var_os(name)",
            "microbox-cli/src/main.rs: non_empty(\"HOME\")",
            "microbox-cli/src/main.rs: non_empty(\"XDG_STATE_HOME\")",
            "microbox-cli/src/update.rs: env::var_os(\"MICROBOX_NO_UPDATE_CHECK\")",
            "microbox/src/child_env.rs: env::var_os(key)",
            "microbox/src/claude/key.rs: env.get(kind.secret()",
            "microbox/src/image/cosign.rs: env::var_os(\"HOME\")",
            "microbox/src/secrets.rs: env.take(var)",
            "microbox/src/secrets/env.rs: env::vars()",
            "microbox/src/secrets/env.rs: self.vars)",
            "microbox/src/secrets/env.rs: self.vars.get(name)",
            "microbox/src/secrets/env.rs: self.vars.keys()",
            "microbox/src/secrets/env.rs: self.vars.remove(name)",
            "microbox/src/secrets/keyring.rs: env.get(variable)",
            "microbox/src/setup/check.rs: env.get(\"DISPLAY\")",
            "microbox/src/setup/check.rs: env.get(\"SUDO_UID\")",
            "microbox/src/setup/check.rs: env.get(\"WAYLAND_DISPLAY\")",
            "microbox/src/update/installation.rs: env::var_os(\"HOME\")",
        ]
    );
}

#[test]
fn no_build_of_microbox_can_have_a_recipe_that_is_not_compiled_in() {
    // INV-06: only the module of the recipes can make one, and nobody can change one; the compiler
    // says so (the examples of `microbox::AgentRecipe`). Tests make their own with the feature
    // `test-recipes`. Nothing but dev-dependencies, which no build of the CLI has, may name it.
    fn mentions(value: &toml::Value, at: &str, found: &mut Vec<String>) {
        match value {
            toml::Value::String(text) if text.contains(FEATURE) => found.push(at.to_owned()),
            toml::Value::Array(values) => {
                for value in values {
                    mentions(value, at, found);
                }
            }
            toml::Value::Table(table) => {
                for (key, value) in table {
                    let at = format!("{at} {key}");
                    if key == FEATURE {
                        found.push(at.clone());
                    }
                    if key != "dev-dependencies" {
                        mentions(value, &at, found);
                    }
                }
            }
            _ => {}
        }
    }
    const FEATURE: &str = "test-recipes";
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut manifests = vec![crates.join("../Cargo.toml")];
    for entry in fs::read_dir(&crates).unwrap() {
        manifests.extend(Some(entry.unwrap().path().join("Cargo.toml")).filter(|m| m.is_file()));
    }
    assert!(manifests.len() >= 4, "{manifests:?}");
    let mut found = Vec::new();
    for manifest in manifests {
        let text = fs::read_to_string(&manifest).unwrap();
        let value = toml::Value::Table(text.parse().unwrap());
        let name = manifest.strip_prefix(&crates).unwrap();
        mentions(&value, name.to_str().unwrap(), &mut found);
    }
    // Where it is defined.
    assert_eq!(found, ["microbox/Cargo.toml features test-recipes"]);
    // And the function that makes them exists only with it.
    let code = fs::read_to_string(crates.join("microbox/src/agent.rs")).unwrap();
    let lines: Vec<&str> = code.lines().map(str::trim).collect();
    let made: Vec<usize> = (0..lines.len())
        .filter(|&at| lines[at].contains("fn for_tests"))
        .collect();
    assert_eq!(made.len(), 1);
    assert_eq!(lines[made[0] - 1], "#[cfg(feature = \"test-recipes\")]");
}
