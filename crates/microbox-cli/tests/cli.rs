//! L1 smoke tests of the `microbox` binary: argument handling, exit codes and `--json`.
//!
//! No real runtime adapter exists yet (ticket 11), so every `run` ends in preflight: on a host
//! without KVM because of KVM, on a host with KVM because the runtime version cannot be read.
//! Either way the exit code is `preflight_failed` and no box starts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Command, Output};

fn microbox(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(args)
        .output()
        .unwrap()
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("microbox-cli-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn run_with_json_prints_a_machine_readable_summary_and_exits_preflight_failed() {
    let dir = temp_dir("json");
    let events = dir.join("events");

    let out = microbox(&[
        "run",
        "--task",
        "echo hello",
        "--events-dir",
        events.to_str().unwrap(),
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let summary: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(summary["status"], "preflight_failed");
    assert_eq!(summary["exit_code"], 3);
    let events_file = PathBuf::from(summary["events_file"].as_str().unwrap());
    assert!(events_file.starts_with(&events), "{events_file:?}");
    assert!(events_file.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_without_json_explains_the_failure_on_stderr() {
    let dir = temp_dir("human");

    let out = microbox(&[
        "run",
        "--task",
        "echo hello",
        "--events-dir",
        dir.to_str().unwrap(),
    ]);

    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("preflight failed"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_command_is_a_usage_error() {
    let out = microbox(&["frobnicate"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn an_unknown_option_is_a_usage_error() {
    let out = microbox(&["run", "--task", "x", "--no-kvm"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn an_unknown_profile_is_a_usage_error() {
    let out = microbox(&["run", "--task", "x", "--profile", "everything"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("unknown profile")
    );
}

#[test]
fn run_without_a_task_is_a_usage_error() {
    let out = microbox(&["run"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn stop_all_on_a_host_without_boxes_succeeds_and_reports_nothing_stopped() {
    let dir = temp_dir("stop-empty");

    let out = microbox(&[
        "stop",
        "--all",
        "--state-dir",
        dir.join("state").to_str().unwrap(),
        "--json",
    ]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let summary: serde_json::Value =
        serde_json::from_str(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert_eq!(summary["stopped"], serde_json::json!([]));
    assert_eq!(summary["failed"], serde_json::json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stop_without_all_is_a_usage_error() {
    let out = microbox(&["stop"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn help_exits_successfully() {
    let out = microbox(&["--help"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("microbox run")
    );
}
