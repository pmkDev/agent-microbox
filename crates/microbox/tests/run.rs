//! L1: the main seam `run(RunRequest, &dyn SandboxRuntime) -> RunOutcome`, driven by a fake runtime.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::{AgentCommand, BoxSpec, ExitCode, Profile, RunStatus, run};
use support::{Call, FakeRuntime, Script, TempDir, kvm_present, request};

#[test]
fn a_run_against_a_healthy_runtime_succeeds_and_destroys_the_box() {
    let dir = TempDir::new("happy");
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert_eq!(outcome.exit_code(), ExitCode::Success);
    assert_eq!(outcome.exit_code().code(), 0);
    assert!(runtime.started());
    assert!(runtime.destroyed());
}

#[test]
fn the_default_profile_is_offline_and_the_box_gets_no_egress() {
    let dir = TempDir::new("offline");
    let runtime = FakeRuntime::new(Script::default());
    let req = request(&dir, kvm_present(&dir));
    assert_eq!(req.profile, Profile::Offline);
    assert_eq!("offline".parse::<Profile>(), Ok(Profile::Offline));

    run(req, &runtime);

    let specs: Vec<BoxSpec> = runtime
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Start(spec) => Some(spec),
            _ => None,
        })
        .collect();
    assert_eq!(specs.len(), 1);
    assert!(specs[0].policy.egress_allow.is_empty());
}

#[test]
fn the_task_is_executed_in_the_started_box() {
    let dir = TempDir::new("task");
    let runtime = FakeRuntime::new(Script::default());

    run(request(&dir, kvm_present(&dir)), &runtime);

    assert!(
        runtime
            .calls()
            .contains(&Call::Exec(AgentCommand::new("echo hello")))
    );
}

#[test]
fn an_agent_exiting_non_zero_fails_the_run_and_still_destroys_the_box() {
    let dir = TempDir::new("agentfail");
    let runtime = FakeRuntime::new(Script {
        exec_exit_code: Ok(42),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.status, RunStatus::AgentFailed { exit_code: 42 });
    assert_eq!(outcome.exit_code(), ExitCode::AgentFailed);
    assert_eq!(outcome.exit_code().code(), 7);
    assert!(runtime.destroyed());
}

#[test]
fn a_runtime_failure_during_exec_is_an_internal_error_and_still_destroys_the_box() {
    let dir = TempDir::new("execfail");
    let runtime = FakeRuntime::new(Script {
        exec_exit_code: Err("vm crashed".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert_eq!(outcome.exit_code().code(), 1);
    assert!(outcome.status.error().unwrap().contains("vm crashed"));
    assert!(runtime.destroyed());
}

#[test]
fn a_box_that_cannot_be_destroyed_fails_the_run_even_if_the_agent_succeeded() {
    let dir = TempDir::new("destroyfail");
    let runtime = FakeRuntime::new(Script {
        destroy: Err("vm still running".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(outcome.status.error().unwrap().contains("vm still running"));
}

#[test]
fn a_box_that_fails_to_start_is_an_internal_error() {
    let dir = TempDir::new("startfail");
    let runtime = FakeRuntime::new(Script {
        start: Err("out of memory".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(outcome.status.error().unwrap().contains("out of memory"));
}
