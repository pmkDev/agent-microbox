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

    for command in [
        &["run", "--task", "true"][..],
        &["claude", "task"],
        &["stop", "--all"],
        &["demo"],
        &["update"],
        &["setup", "--check"],
        &["setup", "--yes"],
    ] {
        let done = Command::new(&program)
            .args(command)
            .current_dir(host.path("home"))
            .env("HOME", host.path("home"))
            .output()
            .unwrap();
        assert_eq!(done.status.code(), Some(3), "{command:?}: {done:?}");
        // Not the same code for a missing /dev/kvm.
        let said = [done.stderr, done.stdout].concat();
        let error = String::from_utf8_lossy(&said);
        assert!(error.contains("can be written by other users"), "{error}");
        assert!(!host.path("home/.microbox").exists());
    }
}

/// Which `cosign` checks an image shows only behind preflight, so with KVM. So the source is
/// checked: every command names the program, and none takes the default, the one on `PATH`.
#[test]
fn no_command_takes_the_default_cosign_or_runtime() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in fs::read_dir(src).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        for named in ["CosignVerifier", "CosignFetcher", "ImageStore"] {
            for default in ["::new(", "::default("] {
                let default = format!("{named}{default}");
                assert!(!text.contains(&default), "{}: {default}", path.display());
            }
        }
        // Only `find_runtime()` in main.rs makes the runtime.
        let runtimes = text.matches("MicrosandboxRuntime::new(").count()
            + text.matches("MicrosandboxRuntime::default(").count();
        let allowed = usize::from(path.ends_with("main.rs"));
        assert!(runtimes <= allowed, "{}", path.display());
    }
}

/// INV-41 with two runtime homes: an installation and a plain `microbox` share the state
/// directory, but neither can stop a box of the other, so neither may say that it did or forget
/// it. The lines of a record: the box, and since this version where it is.
#[test]
fn stop_all_reports_the_box_of_another_microbox_and_does_not_forget_it() {
    let host = host();
    with_private_copies(&host);
    let theirs = host.path("home/.microsandbox/mb/0123456789abcdef");
    fs::create_dir_all(&theirs).unwrap();
    let own = host.path("home/.microbox/fedcba9876543210");
    let records = [
        (
            "live",
            format!("microbox-0123456789abcdef\n{}", theirs.display()),
        ),
        // Of an older microbox.
        ("older", "microbox-0123456789abcdef".to_owned()),
        // The control: a box of this one that is gone already.
        (
            "own",
            format!("microbox-fedcba9876543210\n{}", own.display()),
        ),
    ];
    let record = |name: &str| host.path("state/boxes").join(format!("{name}.box"));
    for (name, content) in &records {
        host.write(&format!("state/boxes/{name}.box"), content);
    }

    let done = Command::new(host.path("share/1.0.0/microbox"))
        .args(["stop", "--all", "--json", "--state-dir"])
        .arg(host.path("state"))
        .env("HOME", host.path("home"))
        .output()
        .unwrap();

    assert_eq!(done.status.code(), Some(1), "{done:?}");
    let report: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(
        report["stopped"],
        serde_json::json!(["microbox-fedcba9876543210"])
    );
    let failed = report["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 2, "{report}");
    let error = failed[0]["error"].as_str().unwrap();
    assert!(error.contains(theirs.to_str().unwrap()), "{error}");
    let error = failed[1]["error"].as_str().unwrap();
    assert!(error.contains(record("older").to_str().unwrap()), "{error}");
    assert!(record("live").exists() && record("older").exists() && theirs.exists());
    assert!(!record("own").exists());
}

/// Its boxes are in `~/.microbox`, so it has to know the home directory.
#[test]
fn an_installation_without_a_home_directory_is_a_usage_error() {
    let host = host();
    with_private_copies(&host);
    for home in [None, Some("relative")] {
        for command in [
            &["run", "--task", "true"][..],
            &["claude", "task"],
            &["stop", "--all"],
            &["demo"],
        ] {
            let mut microbox = Command::new(host.path("share/1.0.0/microbox"));
            microbox
                .args(command)
                .args(["--json", "--state-dir"])
                .arg(host.path("state"))
                .current_dir(host.path("home"))
                .env_remove("HOME");
            if let Some(home) = home {
                microbox.env("HOME", home);
            }
            let done = microbox.output().unwrap();
            assert_eq!(done.status.code(), Some(2), "{command:?}: {done:?}");
            let report: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
            assert_eq!(report["error"], "HOME is not an absolute path");
        }
    }
}
