//! L1: the CLI boots only pinned, signature-verified images (INV-02), observed through the main
//! seam with a fake `ImageVerifier`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use microbox::{
    BootImage, ExitCode, HostEnv, ImageChoice, ImageRejection, PinnedImages, RunRequest, RunStatus,
    SIGNATURE_IDENTITY, run,
};
use support::{
    Call, FakeRuntime, FakeVerifier, Script, TempDir, image_request, kvm_missing, kvm_present,
    pinned_claude, read_events, request,
};

fn booted_image(runtime: &FakeRuntime) -> Option<BootImage> {
    runtime.calls().into_iter().find_map(|c| match c {
        Call::Start(spec) => Some(spec.image),
        _ => None,
    })
}

#[test]
fn a_pinned_image_with_the_release_identity_is_booted_by_its_digest() {
    let dir = TempDir::new("image-ok");
    let runtime = FakeRuntime::new(Script::default());
    let verifier = Arc::new(FakeVerifier::accepting());
    let mut req = request(&dir, kvm_present(&dir));
    req.image = image_request(verifier.clone());

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    let calls = verifier.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0.to_string(), pinned_claude());
    assert_eq!(
        calls[0].1.identity(),
        "https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main"
    );
    assert_eq!(
        calls[0].1.issuer(),
        "https://token.actions.githubusercontent.com"
    );
    assert_eq!(calls[0].1, SIGNATURE_IDENTITY);
    match booted_image(&runtime).unwrap() {
        BootImage::Verified(image) => assert_eq!(image.to_string(), pinned_claude()),
        other => panic!("booted {other:?}"),
    }
    let events = read_events(&outcome.events_file.unwrap());
    let verified: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "image_verified")
        .collect();
    assert_eq!(verified.len(), 1, "{events:?}");
    assert_eq!(verified[0]["image"], pinned_claude());
    assert_eq!(verified[0]["identity"], SIGNATURE_IDENTITY.identity());
    assert_eq!(verified[0]["issuer"], SIGNATURE_IDENTITY.issuer());
    assert!(events.iter().all(|e| e.get("dev_image").is_none()));
}

#[test]
fn an_image_whose_signature_check_fails_is_refused_before_any_box_starts() {
    let dir = TempDir::new("image-bad-sig");
    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.image = image_request(Arc::new(FakeVerifier::rejecting(
        "none of the expected identities matched what was in the certificate",
    )));

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::ImageRejected);
    assert_eq!(outcome.exit_code().code(), 9);
    assert!(matches!(
        outcome.status,
        RunStatus::ImageRejected(ImageRejection::SignatureInvalid { .. })
    ));
    assert!(!runtime.started());
    assert!(outcome.patch_file.is_none());
    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["run_started", "image_rejected", "run_finished"]);
    assert_eq!(events[1]["image"], "microbox-claude");
    let reason = events[1]["reason"].as_str().unwrap();
    assert!(reason.contains(&pinned_claude()), "{reason}");
    assert!(
        reason.contains("none of the expected identities"),
        "{reason}"
    );
    assert_eq!(events[2]["status"], "image_rejected");
    assert_eq!(events[2]["exit_code"], 9);
}

#[test]
fn an_image_name_without_a_pinned_digest_is_refused_without_a_signature_check() {
    let dir = TempDir::new("image-unpinned");
    let runtime = FakeRuntime::new(Script::default());
    let verifier = Arc::new(FakeVerifier::accepting());
    let mut req = request(&dir, kvm_present(&dir));
    req.image = image_request(verifier.clone());
    req.image.choice = ImageChoice::Pinned("microbox-codex".to_owned());

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::ImageRejected);
    assert!(outcome.status.error().unwrap().contains("microbox-codex"));
    assert!(verifier.calls().is_empty());
    assert!(!runtime.started());
    let events = read_events(&outcome.events_file.unwrap());
    assert!(events.iter().any(|e| e["type"] == "image_rejected"));
}

#[test]
fn an_empty_pinned_set_refuses_every_image() {
    let dir = TempDir::new("image-none-pinned");
    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.image.pinned = PinnedImages::from_json(r#"{"commit":null,"images":{}}"#).unwrap();

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::ImageRejected);
    assert!(!runtime.started());
}

#[test]
fn the_image_is_checked_only_on_a_host_that_passed_preflight() {
    let dir = TempDir::new("image-after-preflight");
    let runtime = FakeRuntime::new(Script::default());
    let verifier = Arc::new(FakeVerifier::accepting());
    let mut req = request(&dir, kvm_missing(&dir));
    req.image = image_request(verifier.clone());

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::PreflightFailed);
    assert!(verifier.calls().is_empty());
}

fn dev_request(dir: &TempDir, ci: bool) -> (RunRequest, Arc<FakeVerifier>) {
    let verifier = Arc::new(FakeVerifier::accepting());
    let mut req = request(dir, kvm_present(dir));
    req.image = image_request(verifier.clone());
    req.image.choice = ImageChoice::Dev("microbox-claude:dev".to_owned());
    req.image.ci = ci;
    (req, verifier)
}

#[test]
fn a_dev_image_boots_unverified_and_every_event_of_the_run_is_tagged() {
    let dir = TempDir::new("image-dev");
    let runtime = FakeRuntime::new(Script::default());
    let (req, verifier) = dev_request(&dir, false);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    assert!(verifier.calls().is_empty());
    assert_eq!(
        booted_image(&runtime),
        Some(BootImage::Dev("microbox-claude:dev".to_owned()))
    );
    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        [
            "run_started",
            "image_unverified",
            "workspace_created",
            "run_finished"
        ]
    );
    assert_eq!(events[1]["image"], "microbox-claude:dev");
    for event in &events {
        assert_eq!(event["dev_image"], true, "{event}");
    }
}

#[test]
fn a_dev_image_is_refused_in_ci_before_anything_else_happens() {
    let dir = TempDir::new("image-dev-ci");
    let runtime = FakeRuntime::new(Script::default());
    let (req, verifier) = dev_request(&dir, true);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::ImageRejected);
    assert_eq!(
        outcome.status,
        RunStatus::ImageRejected(ImageRejection::DevImageInCi)
    );
    assert!(runtime.calls().is_empty(), "{:?}", runtime.calls());
    assert!(verifier.calls().is_empty());
    let events = read_events(&outcome.events_file.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["image_rejected", "run_finished"]);
    assert!(events.iter().all(|e| e["dev_image"] == true));
}

#[test]
fn a_secret_value_in_the_verifiers_reason_is_redacted_everywhere() {
    const DUMMY: &str = "dummy-secret-0000";
    let dir = TempDir::new("image-redact");
    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.policy.profiles = vec!["llm-anthropic".to_owned()];
    req.secrets.env = HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)]);
    req.image = image_request(Arc::new(FakeVerifier::rejecting(&format!(
        "registry said: bad token {DUMMY}"
    ))));

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::ImageRejected);
    let events = std::fs::read_to_string(outcome.events_file.as_ref().unwrap()).unwrap();
    let output = format!(
        "{events}\n{}\n{}",
        outcome.summary_json(),
        outcome.status.error().unwrap()
    );
    assert!(!output.contains(DUMMY), "{output}");
    assert!(
        output.contains("bad token [redacted:CLAUDE_CODE_OAUTH_TOKEN]"),
        "{output}"
    );
}

#[test]
fn a_pinned_image_is_accepted_in_ci() {
    let dir = TempDir::new("image-ci");
    let runtime = FakeRuntime::new(Script::default());
    let mut req = request(&dir, kvm_present(&dir));
    req.image.ci = true;

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
}
