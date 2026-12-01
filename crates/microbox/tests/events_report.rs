//! L1: reading a run's event file back for `microbox events`: filter by type, group denials by
//! destination with counts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::{DenialGroup, EventsReport, EventsReportError};
use serde_json::json;

const RUN: &str = "20261201T221500Z-3f9a0c1d2e4b5a69";

fn record(ty: &str, body: serde_json::Value) -> String {
    let mut record = json!({
        "schema_version": 1,
        "run_id": RUN,
        "ts": "2026-12-01T22:15:00.123Z",
        "type": ty,
    });
    record
        .as_object_mut()
        .unwrap()
        .extend(body.as_object().unwrap().clone());
    record.to_string()
}

fn dns(name: &str) -> String {
    record(
        "denial",
        json!({"kind": "dns", "destination": name, "observed_at": "2026-12-01T22:06:13.037122Z"}),
    )
}

fn tcp(name: &str, port: u16) -> String {
    record(
        "denial",
        json!({"kind": "tcp", "destination": name, "ip": "104.20.26.136", "port": port,
               "observed_at": "2026-12-01T22:06:13.037122Z"}),
    )
}

fn run_file() -> String {
    [
        record(
            "run_started",
            json!({"policy": {
                "profiles": ["offline"],
                "project_policy": null,
                "egress_allow": [],
                "tls_interception": false,
            }}),
        ),
        dns("example.com"),
        tcp("example.org", 443),
        dns("example.com"),
        record(
            "egress_allowed",
            json!({"destination": "example.org", "ip": "104.20.26.136", "port": 443,
                   "observed_at": "2026-12-01T22:06:13.121607Z"}),
        ),
        dns("example.org"),
        dns("example.com"),
        tcp("example.org", 80),
        dns("secretdata-4f2a.exfil.example.net"),
        record(
            "run_finished",
            json!({"status": "succeeded", "exit_code": 0}),
        ),
    ]
    .join("\n")
        + "\n"
}

fn group(destination: &str, kinds: &[&str], count: u64) -> DenialGroup {
    DenialGroup {
        destination: destination.to_owned(),
        kinds: kinds.iter().map(|k| (*k).to_owned()).collect(),
        count,
    }
}

#[test]
fn denials_are_grouped_by_destination_most_frequent_first() {
    let report = EventsReport::from_jsonl(&run_file(), &[]).unwrap();

    assert_eq!(report.run_id, RUN);
    assert_eq!(report.events.len(), 10);
    assert_eq!(
        report.denials_by_destination,
        [
            group("example.com", &["dns"], 3),
            group("example.org", &["dns", "tcp"], 3),
            group("secretdata-4f2a.exfil.example.net", &["dns"], 1),
        ]
    );
}

#[test]
fn a_type_filter_keeps_only_events_of_those_types() {
    let types = ["egress_allowed".to_owned(), "run_finished".to_owned()];

    let report = EventsReport::from_jsonl(&run_file(), &types).unwrap();

    let kept: Vec<&str> = report
        .events
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(kept, ["egress_allowed", "run_finished"]);
    assert_eq!(report.denials_by_destination, []);
}

#[test]
fn the_json_report_carries_the_schema_version_events_and_groups() {
    let types = ["denial".to_owned()];
    let report = EventsReport::from_jsonl(&run_file(), &types).unwrap();

    let value: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();

    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["run_id"], RUN);
    assert_eq!(value["events"].as_array().unwrap().len(), 7);
    assert_eq!(
        value["denials_by_destination"][1],
        json!({"destination": "example.org", "kinds": ["dns", "tcp"], "count": 3})
    );
}

#[test]
fn the_human_report_lists_each_destination_with_its_count() {
    let report = EventsReport::from_jsonl(&run_file(), &["denial".to_owned()]).unwrap();

    let text = report.to_human();

    assert!(text.contains(&format!("run {RUN}")), "{text}");
    let (_, table) = text.split_once("denials by destination").unwrap();
    let line = table.lines().find(|l| l.contains("example.org")).unwrap();
    let columns: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(columns, ["3", "dns,tcp", "example.org"], "{text}");
}

#[test]
fn a_record_of_another_schema_version_is_refused() {
    let file = run_file().replacen("\"schema_version\":1", "\"schema_version\":2", 1);

    let err = EventsReport::from_jsonl(&file, &[]).unwrap_err();

    assert!(
        matches!(
            err,
            EventsReportError::UnsupportedSchemaVersion { line: 1, .. }
        ),
        "{err:?}"
    );
}

#[test]
fn a_line_that_is_not_an_event_record_is_refused() {
    let file = format!("{}not json\n", run_file());

    let err = EventsReport::from_jsonl(&file, &[]).unwrap_err();

    assert!(
        matches!(err, EventsReportError::Malformed { line: 11, .. }),
        "{err:?}"
    );
}
