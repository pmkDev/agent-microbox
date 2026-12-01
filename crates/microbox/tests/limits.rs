//! L1: limits (INV-40). Default limits reach the runtime; the host enforces wall-clock and idle
//! limits by destroying the box. Time limits are tiny here so the tests run in milliseconds.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::time::{Duration, Instant};

use microbox::{BoxSpec, ExitCode, LimitKind, Limits, RunStatus, run};
use support::{Call, ExecMode, FakeRuntime, Script, TempDir, kvm_present, read_events, request};

fn started_spec(runtime: &FakeRuntime) -> BoxSpec {
    runtime
        .calls()
        .into_iter()
        .find_map(|c| match c {
            Call::Start(spec) => Some(spec),
            _ => None,
        })
        .unwrap()
}

#[test]
fn the_default_limits_are_the_ones_from_the_spec() {
    // Spec "Limits defaults": 2 vCPU, 4 GB RAM, 5 GB box disk, 30 min wall clock, 5 min idle,
    // 10 MB/s egress, 1 MB patch, 2 parallel boxes per host.
    let limits = Limits::default();
    assert_eq!(limits.vcpus, 2);
    assert_eq!(limits.memory_mib, 4 * 1024);
    assert_eq!(limits.disk_mib, 5 * 1024);
    assert_eq!(limits.wall_clock, Duration::from_secs(30 * 60));
    assert_eq!(limits.idle, Duration::from_secs(5 * 60));
    assert_eq!(limits.egress_bytes_per_sec, 10 * 1024 * 1024);
    assert_eq!(limits.patch_bytes, 1024 * 1024);
    assert_eq!(limits.parallel_boxes, 2);
}

#[test]
fn the_box_is_started_with_the_requests_limits() {
    let dir = TempDir::new("limits-spec");
    let runtime = FakeRuntime::new(Script::default());

    run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(started_spec(&runtime).limits, Limits::default());
}

#[test]
fn a_hanging_agent_hits_the_wall_clock_limit_and_the_box_is_destroyed() {
    let dir = TempDir::new("limits-wall");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(100);
    req.limits.idle = Duration::from_secs(60);

    let begin = Instant::now();
    let outcome = run(req, &runtime);

    assert_eq!(
        outcome.status,
        RunStatus::LimitReached(LimitKind::WallClock)
    );
    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    assert_eq!(outcome.exit_code().code(), 5);
    assert!(runtime.destroyed());
    assert!(begin.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_silent_agent_hits_the_idle_limit_and_the_box_is_destroyed() {
    let dir = TempDir::new("limits-idle");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_secs(60);
    req.limits.idle = Duration::from_millis(100);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.status, RunStatus::LimitReached(LimitKind::Idle));
    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    assert!(runtime.destroyed());
}

#[test]
fn activity_keeps_an_agent_alive_past_the_idle_limit() {
    let dir = TempDir::new("limits-busy");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::BusyFor {
            every: Duration::from_millis(10),
            total: Duration::from_millis(600),
        },
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.idle = Duration::from_millis(300);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
}

#[test]
fn hitting_a_limit_writes_limit_reached_before_run_finished() {
    let dir = TempDir::new("limits-event");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(50);

    let outcome = run(req, &runtime);

    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["run_started", "limit_reached", "run_finished"]);
    assert_eq!(events[1]["limit"], "wall_clock");
    assert_eq!(events[1]["limit_ms"], 50);
    assert_eq!(events[2]["status"], "limit_reached");
    assert_eq!(events[2]["exit_code"], 5);
}

#[test]
fn on_a_limit_the_runtime_log_is_read_before_the_box_is_destroyed() {
    let dir = TempDir::new("limits-log");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(50);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    let calls = runtime.calls();
    let log = calls.iter().position(|c| *c == Call::RuntimeLog).unwrap();
    let destroy = calls
        .iter()
        .position(|c| matches!(c, Call::Destroy(_)))
        .unwrap();
    assert!(log < destroy, "{calls:?}");
    assert_eq!(calls.iter().filter(|c| **c == Call::RuntimeLog).count(), 1);
}

#[test]
fn a_limit_hit_whose_box_cannot_be_destroyed_is_an_internal_error() {
    let dir = TempDir::new("limits-nodestroy");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::BusyFor {
            every: Duration::from_millis(10),
            total: Duration::from_millis(300),
        },
        destroy: Err("vm still running".to_owned()),
        ..Script::default()
    });
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.wall_clock = Duration::from_millis(50);

    let outcome = run(req, &runtime);

    // A box that may still exist outweighs the limit (INV-23).
    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(outcome.status.error().unwrap().contains("vm still running"));
}
