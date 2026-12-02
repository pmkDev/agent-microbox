//! L1: the machine-readable run summary behind `microbox run --json`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::run;
use serde_json::Value;
use support::{FakeRuntime, Script, TempDir, kvm_missing, kvm_present, request};

#[test]
fn the_summary_of_a_successful_run_names_run_status_exit_code_and_event_file() {
    let dir = TempDir::new("summary-ok");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);
    let summary: Value = serde_json::from_str(&outcome.summary_json()).unwrap();

    assert_eq!(summary["schema_version"], 1);
    assert_eq!(summary["run_id"], outcome.run_id.as_str());
    assert_eq!(summary["status"], "succeeded");
    assert_eq!(summary["exit_code"], 0);
    assert_eq!(
        summary["events_file"],
        outcome.events_file.unwrap().to_str().unwrap()
    );
    assert_eq!(summary["error"], Value::Null);
}

#[test]
fn the_summary_of_a_failed_run_carries_the_error() {
    let dir = TempDir::new("summary-fail");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(request(&dir, kvm_missing(&dir)), &runtime);
    let summary: Value = serde_json::from_str(&outcome.summary_json()).unwrap();

    assert_eq!(summary["status"], "preflight_failed");
    assert_eq!(summary["exit_code"], 3);
    assert!(
        summary["error"]
            .as_str()
            .unwrap()
            .contains("KVM is not available")
    );
}

#[test]
fn the_summary_is_a_single_line() {
    let dir = TempDir::new("summary-line");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert!(!outcome.summary_json().contains('\n'));
}
