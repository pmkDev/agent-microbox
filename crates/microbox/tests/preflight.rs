//! L1: preflight through the main seam (INV-01, INV-03). The KVM probe is pointed at test paths.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::{ExitCode, PreflightError, RunStatus, run};
use support::{FakeRuntime, Script, TempDir, kvm_missing, kvm_present, request};

#[test]
fn without_kvm_the_run_aborts_before_any_box_starts() {
    let dir = TempDir::new("nokvm");
    let runtime = FakeRuntime::new(Script::default());
    let probe = kvm_missing(&dir);
    let device = probe.device().to_path_buf();

    let outcome = run(request(&dir, probe), &runtime);

    assert_eq!(
        outcome.status,
        RunStatus::PreflightFailed(PreflightError::KvmMissing { device })
    );
    assert_eq!(outcome.exit_code(), ExitCode::PreflightFailed);
    assert_eq!(outcome.exit_code().code(), 3);
    assert!(!runtime.started(), "no box may start without KVM");
    let message = outcome.status.error().unwrap();
    assert!(message.contains("KVM is not available"), "{message}");
    assert!(message.contains("no-such-kvm"), "{message}");
}

#[test]
fn a_runtime_version_other_than_the_pinned_one_aborts_the_run() {
    let dir = TempDir::new("version");
    let runtime = FakeRuntime::new(Script {
        version: Ok("0.8.5".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(
        outcome.status,
        RunStatus::PreflightFailed(PreflightError::RuntimeVersionMismatch {
            found: "0.8.5".to_owned(),
            pinned: "0.8.7".to_owned(),
        })
    );
    assert_eq!(outcome.exit_code().code(), 3);
    assert!(!runtime.started());
}

#[test]
fn a_runtime_whose_version_cannot_be_read_aborts_the_run() {
    let dir = TempDir::new("noruntime");
    let runtime = FakeRuntime::new(Script {
        version: Err("msb not found".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::PreflightFailed);
    assert!(outcome.status.error().unwrap().contains("msb not found"));
    assert!(!runtime.started());
}

#[test]
fn a_host_on_which_the_runtime_can_start_no_box_aborts_the_run() {
    let dir = TempDir::new("unfit");
    let runtime = FakeRuntime::new(Script {
        check_host: Err("the home directory has too long a path".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::PreflightFailed);
    assert_eq!(
        outcome.status.error().unwrap(),
        "the home directory has too long a path"
    );
    assert!(!runtime.started());
}
