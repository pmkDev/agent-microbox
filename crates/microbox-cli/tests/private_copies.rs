//! L1: the real binary beside its own copies of `cosign` and the runtime (ADR-0018), as
//! `install.sh` puts them there. `fetch` shows which `cosign` it starts; that needs no KVM.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output};

// Shared with the checks of the workflows; this file needs only a part of it.
#[allow(dead_code)]
mod workflow_support;
use workflow_support::Scratch;

const PRIVATE: &str = "share/1.0.0/microbox-private";

/// A host with another `cosign` on `PATH`. Either notes that it was started, and fails.
fn host() -> Scratch {
    let host = Scratch::new();
    host.program("cosign", &noting(&host, "the host's"));
    for dir in ["share/1.0.0", "home"] {
        fs::create_dir_all(host.path(dir)).unwrap();
    }
    // `cp` and not this process: a test that starts a program at the same moment would hold the
    // file open for writing, and then it cannot be started.
    let copied = Command::new("cp")
        .arg(env!("CARGO_BIN_EXE_microbox"))
        .arg(host.path("share/1.0.0/microbox"))
        .status()
        .unwrap();
    assert!(copied.success());
    host
}

fn noting(host: &Scratch, whose: &str) -> String {
    let notes = host.path("started").display().to_string();
    format!("#!/bin/sh\necho \"{whose}\" >> '{notes}'\nexit 1\n")
}

fn with_private_copies(host: &Scratch) {
    host.write(&format!("{PRIVATE}/msb"), "dummy");
    host.write(&format!("{PRIVATE}/cosign"), &noting(host, "its own"));
    for name in ["", "msb", "cosign"] {
        let path = host.path(PRIVATE).join(name);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn fetch(host: &Scratch, program: &PathBuf) -> (Output, String) {
    let _ = fs::remove_file(host.path("started"));
    let done = Command::new(program)
        .args(["fetch", "--json", "--image", "microbox-base", "--store"])
        .arg(host.path("store"))
        .env("PATH", host.search_path())
        .env("HOME", host.path("home"))
        .output()
        .unwrap();
    let started = fs::read_to_string(host.path("started")).unwrap_or_default();
    (done, started)
}

#[test]
fn an_installation_starts_its_own_cosign_also_through_a_link() {
    let host = host();
    let program = host.path("share/1.0.0/microbox");
    assert_eq!(fetch(&host, &program).1, "the host's\n");

    with_private_copies(&host);
    fs::create_dir_all(host.path("home/.local/bin")).unwrap();
    let link = host.path("home/.local/bin/microbox");
    symlink(&program, &link).unwrap();
    for start in [program, link] {
        assert_eq!(fetch(&host, &start).1, "its own\n");
    }
}

#[test]
fn copies_that_others_can_change_start_nothing() {
    let host = host();
    with_private_copies(&host);
    let open = fs::Permissions::from_mode(0o777);
    fs::set_permissions(host.path(PRIVATE), open).unwrap();

    let program = host.path("share/1.0.0/microbox");
    let (done, started) = fetch(&host, &program);

    assert_eq!(started, "");
    assert_eq!(done.status.code(), Some(3), "{done:?}");
    let report: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("can be written by other users"), "{error}");

    for command in [&["run", "--task", "true"][..], &["stop", "--all"]] {
        let done = Command::new(&program)
            .args(command)
            .current_dir(host.path("home"))
            .env("HOME", host.path("home"))
            .output()
            .unwrap();
        assert_eq!(done.status.code(), Some(3), "{command:?}: {done:?}");
        assert!(!host.path("home/.microbox").exists());
    }
}
