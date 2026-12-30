//! L1: denials the runtime logs become host-side events of the run (INV-50), observed through
//! the main seam with a fake runtime that emits scripted runtime-log lines.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::{ExitCode, run};
use serde_json::{Value, json};
use support::{FakeRuntime, Script, TempDir, kvm_present, read_events, request};

const DNS_DENIED: &str = "2026-12-01T22:06:13.037122Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=secretdata-4f2a.exfil.example.net";
const DNS_DENIED_DUPLICATE: &str = "2026-12-01T22:06:13.037128Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=secretdata-4f2a.exfil.example.net";
const TCP_DENIED: &str = "2026-12-01T21:56:41.590679Z DEBUG microsandbox_network::engine::tcp::proxy: TCP egress denied by domain policy dst=169.254.169.254:80 source=\"cache\"";
const TLS_ALLOWED: &str = "2026-12-01T22:06:13.121607Z DEBUG microsandbox_network::engine::tls::proxy: TLS intercept sni=example.org dst=104.20.26.136:443 guest_dst=104.20.26.136:443";
const UNRELATED: &str = "2026-12-01T22:06:12.157844Z DEBUG microsandbox_network::engine::icmp::relay: unprivileged ICMPv4 echo backend unavailable — external ICMPv4 relay disabled";

fn script_with_log(lines: &[&str]) -> Script {
    Script {
        runtime_log: Ok(lines.iter().map(|l| (*l).to_owned()).collect()),
        ..Script::default()
    }
}

/// The event body without the envelope fields (`schema_version`, `run_id`, `ts`).
fn body(event: &Value) -> Value {
    let mut event = event.clone();
    for key in ["schema_version", "run_id", "ts"] {
        event.as_object_mut().unwrap().remove(key);
    }
    event
}

#[test]
fn runtime_log_denials_and_allowed_connections_are_recorded_as_events_of_the_run() {
    let dir = TempDir::new("denials");
    let runtime = FakeRuntime::new(script_with_log(&[
        UNRELATED,
        DNS_DENIED,
        DNS_DENIED_DUPLICATE,
        TCP_DENIED,
        TLS_ALLOWED,
    ]));

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        [
            "run_started",
            "image_verified",
            "workspace_created",
            "denial",
            "denial",
            "egress_allowed",
            "run_finished"
        ]
    );
    for event in &events {
        assert_eq!(event["schema_version"], 1);
        assert_eq!(event["run_id"], outcome.run_id.as_str());
    }
    assert_eq!(
        body(&events[3]),
        json!({
            "type": "denial",
            "kind": "dns",
            "destination": "secretdata-4f2a.exfil.example.net",
            "observed_at": "2026-12-01T22:06:13.037122Z",
        })
    );
    assert_eq!(
        body(&events[4]),
        json!({
            "type": "denial",
            "kind": "tcp",
            "destination": "169.254.169.254",
            "ip": "169.254.169.254",
            "port": 80,
            "observed_at": "2026-12-01T21:56:41.590679Z",
        })
    );
    assert_eq!(
        body(&events[5]),
        json!({
            "type": "egress_allowed",
            "destination": "example.org",
            "ip": "104.20.26.136",
            "port": 443,
            "observed_at": "2026-12-01T22:06:13.121607Z",
        })
    );
}

#[test]
fn run_finished_counts_the_denials_of_the_run_by_kind() {
    let dir = TempDir::new("denials-counted");
    let runtime = FakeRuntime::new(Script {
        secret_violations: vec![microbox::SecretViolation {
            secret: "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
            destination: "evil.example.com".to_owned(),
            observed_at: "2026-12-01T22:06:13.037122Z".to_owned(),
        }],
        // The duplicate DNS line is one query; the allowed connection is no denial.
        ..script_with_log(&[DNS_DENIED, DNS_DENIED_DUPLICATE, TCP_DENIED, TLS_ALLOWED])
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    let events = read_events(&outcome.events_file.unwrap());
    let finished = events.iter().find(|e| e["type"] == "run_finished").unwrap();
    assert_eq!(
        finished["denials"],
        json!({"dns": 1, "tcp": 1, "secret_violation": 1}),
        "{finished}"
    );
}

#[test]
fn a_run_without_denials_reports_zero_counts() {
    let dir = TempDir::new("denials-none");
    let runtime = FakeRuntime::new(script_with_log(&[TLS_ALLOWED]));

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    let events = read_events(&outcome.events_file.unwrap());
    let finished = events.iter().find(|e| e["type"] == "run_finished").unwrap();
    assert_eq!(
        finished["denials"],
        json!({"dns": 0, "tcp": 0, "secret_violation": 0}),
        "{finished}"
    );
}

#[test]
fn the_runtime_log_is_read_before_the_box_is_destroyed() {
    let dir = TempDir::new("denials-order");
    let runtime = FakeRuntime::new(script_with_log(&[DNS_DENIED]));

    run(request(&dir, kvm_present(&dir)), &runtime);

    let calls = runtime.calls();
    let log = calls
        .iter()
        .position(|c| *c == support::Call::RuntimeLog)
        .unwrap();
    let destroy = calls
        .iter()
        .position(|c| matches!(c, support::Call::Destroy(_)))
        .unwrap();
    assert!(log < destroy, "{calls:?}");
}

#[test]
fn denials_are_recorded_when_the_agent_fails() {
    let dir = TempDir::new("denials-agent-failed");
    let runtime = FakeRuntime::new(Script {
        exec_exit_code: Ok(1),
        ..script_with_log(&[DNS_DENIED])
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::AgentFailed);
    let events = read_events(&outcome.events_file.unwrap());
    assert!(events.iter().any(|e| e["type"] == "denial"), "{events:?}");
}

#[test]
fn a_run_whose_runtime_log_cannot_be_read_is_an_internal_error_and_still_destroys_the_box() {
    // Denials could be missing from the record (INV-50), so the run cannot be trusted.
    let dir = TempDir::new("denials-unreadable");
    let runtime = FakeRuntime::new(Script {
        runtime_log: Err("runtime.log vanished".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(
        outcome
            .status
            .error()
            .unwrap()
            .contains("runtime.log vanished"),
        "{:?}",
        outcome.status
    );
    assert!(runtime.destroyed());
}
