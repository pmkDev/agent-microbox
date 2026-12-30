//! L1: the JSONL event file every run writes (INV-51), observed through the main seam.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::{ExitCode, run};
use serde_json::Value;
use support::{FakeRuntime, Script, TempDir, kvm_missing, kvm_present, read_events, request};

/// Fields every event record carries, whatever its type.
fn assert_envelope(event: &Value, run_id: &str, ty: &str) {
    assert_eq!(event["schema_version"], 1, "{event}");
    assert_eq!(event["run_id"], run_id, "{event}");
    assert_eq!(event["type"], ty, "{event}");
    let ts = event["ts"].as_str().unwrap();
    // RFC 3339 UTC with milliseconds, e.g. 2026-12-01T22:15:00.123Z
    assert_eq!(ts.len(), 24, "{ts}");
    assert!(ts.ends_with('Z') && ts.as_bytes()[10] == b'T', "{ts}");
}

#[test]
fn a_run_writes_run_started_and_run_finished_to_its_own_jsonl_file() {
    let dir = TempDir::new("events-ok");
    let runtime = FakeRuntime::new(Script::default());
    let req = request(&dir, kvm_present(&dir));
    let events_dir = req.events_dir.clone();

    let outcome = run(req, &runtime);

    let file = outcome.events_file.clone().unwrap();
    let run_id = outcome.run_id.as_str();
    assert_eq!(file, events_dir.join(format!("{run_id}.jsonl")));
    let events = read_events(&file);
    assert_eq!(events.len(), 4, "{events:?}");
    assert_envelope(&events[0], run_id, "run_started");
    assert_envelope(&events[1], run_id, "image_verified");
    assert_envelope(&events[2], run_id, "workspace_created");
    assert_envelope(&events[3], run_id, "run_finished");
    assert_eq!(
        events[0]["policy"],
        serde_json::json!({
            "profiles": ["offline"],
            "project_policy": null,
            "egress_allow": [],
            "tls_interception": false,
            "secrets": [],
        })
    );
    assert_eq!(events[3]["status"], "succeeded");
    assert_eq!(events[3]["exit_code"], 0);
}

#[test]
fn a_preflight_failure_is_recorded_in_the_event_file() {
    let dir = TempDir::new("events-preflight");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(request(&dir, kvm_missing(&dir)), &runtime);

    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["run_started", "run_finished"]);
    assert_eq!(events[1]["status"], "preflight_failed");
    assert_eq!(events[1]["exit_code"], 3);
    assert!(
        events[1]["error"]
            .as_str()
            .unwrap()
            .contains("KVM is not available")
    );
}

#[test]
fn every_run_gets_a_distinct_run_id_and_file() {
    let dir = TempDir::new("events-distinct");
    let runtime = FakeRuntime::new(Script::default());

    let a = run(request(&dir, kvm_present(&dir)), &runtime);
    let b = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_ne!(a.run_id, b.run_id);
    assert_ne!(a.events_file, b.events_file);
}

#[test]
fn without_a_writable_event_file_no_box_starts() {
    let dir = TempDir::new("events-unwritable");
    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    // A regular file where the events directory should be: the event file cannot be created.
    std::fs::write(dir.path().join("blocked"), b"").unwrap();
    req.events_dir = dir.path().join("blocked");

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert_eq!(outcome.events_file, None);
    assert!(
        !runtime.started(),
        "a run without an event record must not start a box"
    );
}
