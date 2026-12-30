//! L1: `microbox setup` as a process: its options, what it does without a terminal, and that a look
//! writes nothing. What it finds and does is in `crates/microbox/tests/setup.rs`, on machines that
//! do not exist.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)]
#[path = "../../microbox/tests/support/pty.rs"]
mod pty;
#[allow(dead_code)]
mod workflow_support;

use std::fs;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use pty::Pty;
use workflow_support::Scratch;

const DUMMY: &str = "dummy-secret-0000";

/// A machine without `git`, `curl` and `cosign`, where a step would be noted: `sudo` is a program of
/// the test. L1 hosts have no usable KVM either.
fn host() -> Scratch {
    let host = Scratch::new();
    fs::create_dir(host.path("home")).unwrap();
    let notes = host.path("changes").display().to_string();
    host.program(
        "sudo",
        &format!("#!/bin/sh\n[ \"$1\" = --version ] || echo \"$*\" >> '{notes}'\n"),
    );
    host
}

fn prepared(host: &Scratch, command: &mut Command) {
    command
        .env_clear()
        .env("PATH", host.search_path())
        .env("HOME", host.path("home"))
        .env("ANTHROPIC_API_KEY", DUMMY)
        .current_dir(host.path("home"));
}

fn setup(host: &Scratch, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_microbox"));
    prepared(host, &mut command);
    command.arg("setup").args(args).stdin(Stdio::null());
    command.output().unwrap()
}

fn is_untouched(host: &Scratch) -> bool {
    !host.path("changes").exists() && fs::read_dir(host.path("home")).unwrap().count() == 0
}

#[test]
fn a_look_as_json_is_one_line_and_changes_nothing() {
    let host = host();
    let output = setup(&host, &["--check", "--json"]);

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["status"], "preflight_failed");
    assert_eq!(report["exit_code"], 3);
    let findings = report["findings"].as_array().unwrap();
    let state = |name: &str| {
        let finding = findings.iter().find(|f| f["finding"] == name).unwrap();
        finding["result"].as_str().unwrap().to_owned()
    };
    assert_eq!(findings.len(), 11);
    assert_eq!(state("runtime"), "missing");
    assert_eq!(state("key"), "ok");
    assert!(!stdout.contains(DUMMY));
    // The reason stands on stderr too, as with every command.
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("microbox: no box can start here yet: "),
        "{stderr}"
    );
    assert!(is_untouched(&host));
}

#[test]
fn a_look_for_people_is_on_stdout() {
    let host = host();
    let output = setup(&host, &["--check"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("MISSING    Runtime: "), "{stdout}");
    assert!(stdout.contains("Key for Claude Code: "), "{stdout}");
    assert!(!stdout.contains(DUMMY));
    assert!(is_untouched(&host));
}

#[test]
fn options_that_make_no_sense_are_refused() {
    let host = host();
    for (args, says) in [
        (&["--json"][..], "`--json` only together with `--check`"),
        (
            &["--yes", "--json"],
            "`--json` only together with `--check`",
        ),
        (&["--yes", "--check"], "it does not go with `--yes`"),
        (&["--force"], "unknown option `--force` for `setup`"),
    ] {
        let output = setup(&host, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(says), "{stderr}");
        if args.contains(&"--json") {
            let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(error["exit_code"], 2);
        }
    }
    assert!(is_untouched(&host));
}

#[test]
fn without_a_terminal_it_asks_nothing_and_names_the_options() {
    let host = host();
    let output = setup(&host, &[]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("`microbox setup --yes`"), "{stderr}");
    assert!(stderr.contains("--check"), "{stderr}");
    assert!(is_untouched(&host));
}

/// With a terminal it asks nothing in CI, and nothing in the background, where a question would
/// stop it for good.
#[test]
fn it_asks_only_the_user_who_has_the_terminal() {
    let program = env!("CARGO_BIN_EXE_microbox");
    for (script, ci, code) in [
        ("exec \"$0\" setup", true, 2),
        // `timeout` puts it into a process group of its own.
        ("timeout 60 \"$0\" setup", false, 2),
        // It is somebody's turn, and nothing here can be brought: that is said before a question.
        ("exec \"$0\" setup", false, 3),
    ] {
        let host = host();
        let pty = Pty::new();
        let mut command = Command::new("setsid");
        prepared(&host, &mut command);
        command
            .args(["--ctty", "--wait", "sh", "-c", script, program])
            .stdin(pty.stdin())
            .stdout(pty.stdin())
            .stderr(pty.stdin());
        if ci {
            command.env("CI", "");
        }
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(50);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "it waits: {}", pty.screen());
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(code), "{script}: {}", pty.screen());
        assert!(is_untouched(&host));
    }
}
