//! L1: `CosignVerifier`, the production `ImageVerifier`, against a stand-in `cosign` executable
//! that replays the fixtures in `tests/fixtures/cosign/` (INV-02). It must fail closed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use microbox::{CosignVerifier, ImageRef, ImageVerifier, SIGNATURE_IDENTITY};
use support::{TempDir, pinned_claude};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/cosign")
        .join(name)
}

/// A stand-in `cosign` that records its arguments (one per line), prints `stdout` and `stderr`
/// and exits with `exit`.
fn fake_cosign(dir: &TempDir, stdout: &str, stderr: &str, exit: i32) -> PathBuf {
    let out = dir.path().join("stdout");
    let err = dir.path().join("stderr");
    std::fs::write(&out, stdout).unwrap();
    std::fs::write(&err, stderr).unwrap();
    let program = dir.path().join("cosign");
    support::write_executable(
        &program,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{args}'\ncat '{out}'\ncat '{err}' >&2\nexit {exit}\n",
            args = dir.path().join("args").display(),
            out = out.display(),
            err = err.display(),
        ),
    );
    program
}

fn recorded_args(dir: &TempDir) -> Vec<String> {
    std::fs::read_to_string(dir.path().join("args"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn read(name: &str) -> String {
    std::fs::read_to_string(fixture(name)).unwrap()
}

fn image() -> ImageRef {
    ImageRef::parse(&pinned_claude()).unwrap()
}

#[test]
fn a_signature_by_the_release_workflow_passes_and_cosign_gets_fixed_arguments() {
    let dir = TempDir::new("cosign-ok");
    let program = fake_cosign(
        &dir,
        &read("verify-ok.stdout"),
        &read("verify-ok.stderr"),
        0,
    );

    CosignVerifier::with_program(program)
        .verify(&image(), &SIGNATURE_IDENTITY)
        .unwrap();

    assert_eq!(
        recorded_args(&dir),
        [
            "verify",
            "--certificate-identity",
            "https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main",
            "--certificate-oidc-issuer",
            "https://token.actions.githubusercontent.com",
            "--",
            &pinned_claude(),
        ]
    );
}

#[test]
fn an_unsigned_image_is_refused_with_cosigns_reason() {
    let dir = TempDir::new("cosign-unsigned");
    let program = fake_cosign(&dir, "", &read("unsigned.stderr"), 1);

    let err = CosignVerifier::with_program(program)
        .verify(&image(), &SIGNATURE_IDENTITY)
        .unwrap_err();

    assert!(err.to_string().contains("no signatures found"), "{err}");
}

#[test]
fn an_image_signed_by_another_identity_is_refused() {
    let dir = TempDir::new("cosign-wrong-identity");
    let program = fake_cosign(&dir, "", &read("wrong-identity.stderr"), 1);

    let err = CosignVerifier::with_program(program)
        .verify(&image(), &SIGNATURE_IDENTITY)
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("none of the expected identities matched"),
        "{err}"
    );
}

#[test]
fn a_success_for_another_digest_is_refused() {
    let dir = TempDir::new("cosign-other-digest");
    let stdout = read("verify-ok.stdout").replace(
        "0000000000000000000000000000000000000000000000000000000000000001",
        "0000000000000000000000000000000000000000000000000000000000000002",
    );
    let program = fake_cosign(&dir, &stdout, "", 0);

    let err = CosignVerifier::with_program(program)
        .verify(&image(), &SIGNATURE_IDENTITY)
        .unwrap_err();

    assert!(err.to_string().contains("digest"), "{err}");
}

#[test]
fn a_success_naming_another_subject_or_issuer_is_refused() {
    for (from, to) in [
        (
            "\"Subject\":\"https://github.com/pmkDev/agent-microbox/",
            "\"Subject\":\"https://github.com/someone-else/",
        ),
        (
            "\"Issuer\":\"https://token.actions.githubusercontent.com\"",
            "\"Issuer\":\"https://issuer.example.invalid\"",
        ),
    ] {
        let dir = TempDir::new("cosign-other-subject");
        let stdout = read("verify-ok.stdout").replace(from, to);
        assert_ne!(stdout, read("verify-ok.stdout"));
        let program = fake_cosign(&dir, &stdout, "", 0);

        let result = CosignVerifier::with_program(program).verify(&image(), &SIGNATURE_IDENTITY);

        assert!(result.is_err(), "accepted {to}");
    }
}

#[test]
fn a_success_without_readable_output_is_refused() {
    for stdout in ["", "not json", "[]", "{}"] {
        let dir = TempDir::new("cosign-garbage");
        let program = fake_cosign(&dir, stdout, "", 0);

        let result = CosignVerifier::with_program(program).verify(&image(), &SIGNATURE_IDENTITY);

        assert!(result.is_err(), "accepted {stdout:?}");
    }
}

#[test]
fn a_missing_cosign_fails_closed() {
    let dir = TempDir::new("cosign-missing");

    let err = CosignVerifier::with_program(dir.path().join("no-such-cosign"))
        .verify(&image(), &SIGNATURE_IDENTITY)
        .unwrap_err();

    assert!(err.to_string().contains("cosign"), "{err}");
}

#[test]
fn a_hanging_cosign_is_stopped_and_fails_closed() {
    let dir = TempDir::new("cosign-hang");
    let program = dir.path().join("cosign");
    support::write_executable(&program, "#!/bin/sh\nexec sleep 30\n");
    let started = Instant::now();

    let err = CosignVerifier::with_program(program)
        .with_timeout(Duration::from_millis(300))
        .verify(&image(), &SIGNATURE_IDENTITY)
        .unwrap_err();

    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(err.to_string().contains("did not finish"), "{err}");
}

#[test]
fn signature_checks_at_the_same_time_take_turns() {
    // cosign keeps Sigstore's keys in the user's home and fails when another cosign writes there
    // at the same moment (#117). This one fails whenever another one runs.
    let dir = TempDir::new("cosign-turns");
    let busy = dir.path().join("busy");
    let ok = fake_cosign(&dir, &read("verify-ok.stdout"), "", 0);
    let program = dir.path().join("only-one");
    support::write_executable(
        &program,
        &format!(
            "#!/bin/sh\nmkdir '{busy}' || {{ echo 'Error: failed to persist metadata' >&2; exit 1; }}\n\
             sleep 0.2\nrmdir '{busy}'\nexec '{ok}' \"$@\"\n",
            busy = busy.display(),
            ok = ok.display(),
        ),
    );
    let verifier = CosignVerifier::with_program(program);

    let checks: Vec<_> = std::thread::scope(|scope| {
        let checks: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| verifier.verify(&image(), &SIGNATURE_IDENTITY)))
            .collect();
        checks.into_iter().map(|c| c.join().unwrap()).collect()
    });

    for check in checks {
        check.unwrap();
    }
}

/// Set for [`refused_check`] when it runs in a process of its own: the `cosign` to use.
const COSIGN: &str = "MICROBOX_TEST_COSIGN";

/// No test by itself: [`refusal_with_home`] runs it with another `HOME`, which a test cannot
/// change in its own process.
#[test]
fn refused_check() {
    if let Some(program) = std::env::var_os(COSIGN) {
        let refused = CosignVerifier::with_program(program).verify(&image(), &SIGNATURE_IDENTITY);
        println!("{}", refused.unwrap_err());
    }
}

/// The error of a check that cosign refuses, started in `dir` with `home`.
fn refusal_with_home(dir: &TempDir, home: &Path) -> String {
    let program = fake_cosign(dir, "", &read("unsigned.stderr"), 1);
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["refused_check", "--exact", "--nocapture"])
        .env("HOME", home)
        .env(COSIGN, program)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn a_check_without_the_lock_goes_on_and_its_refusal_says_so() {
    let dir = TempDir::new("cosign-no-lock");
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();

    let refusal = refusal_with_home(&dir, &home);
    assert!(refusal.contains("no signatures found"), "{refusal}");
    assert!(!refusal.contains("without the lock"), "{refusal}");
    assert!(home.join(".sigstore/microbox.lock").is_file());

    std::fs::remove_dir_all(home.join(".sigstore")).unwrap();
    std::fs::write(home.join(".sigstore"), "no directory").unwrap();
    for home in [home.as_path(), Path::new("")] {
        let refusal = refusal_with_home(&dir, home);
        assert!(refusal.contains("no signatures found"), "{refusal}");
        assert!(refusal.contains("without the lock"), "{refusal}");
    }
    // Where it was started stays clean.
    assert!(!dir.path().join(".sigstore").exists());
}
