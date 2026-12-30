//! L1: toolchain bundles (INV-04, ADR-0013), observed through the main seam with a fake
//! `BundleFetcher` that writes what a registry would hand out.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::Path;
use std::sync::Arc;

use microbox::{
    BundleFetcher, CosignFetcher, ExitCode, HostEnv, ImageChoice, ImageRef, PinnedToolchains,
    RunRequest, RunStatus, SIGNATURE_IDENTITY, Toolchain, ToolchainRejection, run,
};
use support::{
    ARCHIVE, Bundle, Call, FakeRuntime, FakeVerifier, GZIP_LAYER, PYTHON, Script, SetupHang,
    Supply, TempDir, base_commit_with_policy, kvm_missing, kvm_present, list_tree, python_bundle,
    read_events, request, sha256, toolchain, toolchain_supply, write_executable,
};

fn event_types(events: &[serde_json::Value]) -> Vec<&str> {
    events.iter().map(|e| e["type"].as_str().unwrap()).collect()
}

#[test]
fn a_version_that_is_not_pinned_ends_the_run_at_once_and_lists_the_available_ones() {
    let dir = TempDir::new("toolchain-missing");
    let runtime = FakeRuntime::new(Script::default());
    let verifier = Arc::new(FakeVerifier::accepting());
    let supply = toolchain_supply(python_bundle(), verifier.clone());
    // Even a host without KVM says so: nothing of the host is needed to know it.
    let mut req = request(&dir, kvm_missing(&dir));
    req.toolchains = supply.request();
    req.policy.toolchains = vec![toolchain("python@3.13")];

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::ToolchainRejected);
    assert_eq!(outcome.exit_code().code(), 11);
    assert_eq!(
        outcome.status,
        RunStatus::ToolchainRejected(ToolchainRejection::NotAvailable {
            toolchain: "python@3.13".to_owned(),
            available: vec![PYTHON.to_owned()],
        })
    );
    let error = outcome.status.error().unwrap();
    assert!(error.contains("`python@3.13`"), "{error}");
    assert!(error.contains("available: python@3.13.18"), "{error}");
    assert!(runtime.calls().is_empty(), "{:?}", runtime.calls());
    assert!(verifier.calls().is_empty());
    assert_eq!(supply.fetched(), 0);
    let events = read_events(&outcome.events_file.unwrap());
    assert_eq!(
        event_types(&events),
        ["run_started", "toolchain_rejected", "run_finished"]
    );
    assert_eq!(events[1]["toolchain"], "python@3.13");
    assert_eq!(events[1]["reason"], error);
    assert_eq!(events[2]["exit_code"], 11);
}

/// A request for [`PYTHON`] on a host that can run boxes.
fn python_request(dir: &TempDir, supply: &Supply) -> RunRequest {
    let mut req = request(dir, kvm_present(dir));
    req.toolchains = supply.request();
    req.policy.toolchains = vec![toolchain(PYTHON)];
    req
}

fn accepted_supply(bundle: Bundle) -> Supply {
    toolchain_supply(bundle, Arc::new(FakeVerifier::accepting()))
}

fn calls(runtime: &FakeRuntime) -> Vec<String> {
    runtime.calls().iter().map(Call::short).collect()
}

/// Runs with `supply` and expects the bundle to be refused before a box starts; returns the
/// reason, the same in the outcome and in the `toolchain_rejected` event.
fn refused(label: &str, supply: &Supply) -> String {
    let dir = TempDir::new(label);
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(python_request(&dir, supply), &runtime);
    assert_eq!(outcome.exit_code(), ExitCode::ToolchainRejected);
    assert!(!runtime.started(), "{label}: a box was started");
    let events = read_events(outcome.events_file.as_ref().unwrap());
    assert_eq!(
        event_types(&events),
        [
            "run_started",
            "image_verified",
            "toolchain_rejected",
            "run_finished"
        ]
    );
    assert_eq!(events[2]["toolchain"], PYTHON);
    let error = outcome.status.error().unwrap();
    assert_eq!(events[2]["reason"], error);
    // Nothing that was fetched stays on the host.
    assert_eq!(
        list_tree(&dir.path().join("state/toolchains")),
        Vec::<String>::new()
    );
    error
}

#[test]
fn a_verified_bundle_is_copied_into_the_box_between_the_image_scan_and_the_workspace() {
    let dir = TempDir::new("toolchain-ok");
    let runtime = FakeRuntime::new(Script::default());
    let supply = accepted_supply(python_bundle());

    let outcome = run(python_request(&dir, &supply), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
    assert_eq!(
        calls(&runtime)[..5],
        [
            "start",
            "login_state",
            "copy_in python@3.13.18",
            "copy_in",
            "exec"
        ]
    );
    assert!(
        runtime
            .calls()
            .contains(&Call::CopyInToolchain(PYTHON.to_owned(), ARCHIVE.to_vec()))
    );
    // The signature is checked for exactly the pinned digest and the images' identity.
    let checked = supply.verifier.calls();
    assert_eq!(checked.len(), 1);
    assert_eq!(checked[0].0.to_string(), supply.bundle.reference());
    assert_eq!(checked[0].1, SIGNATURE_IDENTITY);

    let events = read_events(&outcome.events_file.unwrap());
    assert_eq!(
        event_types(&events),
        [
            "run_started",
            "image_verified",
            "toolchain_verified",
            "workspace_created",
            "toolchain_copied",
            "run_finished"
        ]
    );
    assert_eq!(
        events[0]["policy"]["toolchains"],
        serde_json::json!([{"name": "python", "version": "3.13.18", "origin": "caller"}])
    );
    assert_eq!(events[2]["toolchain"], PYTHON);
    assert_eq!(events[2]["bundle"], supply.bundle.reference());
    assert_eq!(events[2]["identity"], SIGNATURE_IDENTITY.identity());
    assert_eq!(events[2]["issuer"], SIGNATURE_IDENTITY.issuer());
    assert_eq!(events[4]["toolchain"], PYTHON);
    assert_eq!(events[4]["bytes"], ARCHIVE.len());
    assert!(events[4]["duration_ms"].is_u64());
    assert_eq!(
        list_tree(&dir.path().join("state/toolchains")),
        Vec::<String>::new()
    );
}

#[test]
fn a_run_that_names_no_toolchain_fetches_and_copies_none() {
    let dir = TempDir::new("toolchain-none");
    let runtime = FakeRuntime::new(Script::default());
    let supply = accepted_supply(python_bundle());
    let mut req = python_request(&dir, &supply);
    req.policy.toolchains.clear();

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    assert_eq!(calls(&runtime)[..3], ["start", "login_state", "copy_in"]);
    assert_eq!(supply.fetched(), 0);
    let events = read_events(&outcome.events_file.unwrap());
    assert!(events[0]["policy"].get("toolchains").is_none());
}

#[test]
fn a_bundle_with_a_wrong_signature_is_refused_and_not_even_fetched() {
    let supply = toolchain_supply(
        python_bundle(),
        Arc::new(FakeVerifier::rejecting(
            "none of the expected identities matched what was in the certificate",
        )),
    );
    let reason = refused("toolchain-signature", &supply);
    assert!(reason.contains(&supply.bundle.reference()), "{reason}");
    assert!(
        reason.contains("none of the expected identities"),
        "{reason}"
    );
    assert_eq!(supply.fetched(), 0);
}

#[test]
fn a_bundle_whose_bytes_do_not_match_the_pinned_digest_is_refused() {
    // The registry (or anyone on the way) hands out another layer under the same digest.
    let mut supply = accepted_supply(python_bundle());
    let fetcher = Arc::get_mut(&mut supply.fetcher).unwrap();
    fetcher.served[1].1 = b"something else".to_vec();
    let reason = refused("toolchain-layer", &supply);
    assert!(reason.contains(&sha256(ARCHIVE)), "{reason}");
    assert!(reason.contains(&sha256(b"something else")), "{reason}");

    // Or a manifest that names another, itself consistent, layer.
    let mut supply = accepted_supply(python_bundle());
    let other = Bundle::new(&[(GZIP_LAYER, b"something else")]);
    let fetcher = Arc::get_mut(&mut supply.fetcher).unwrap();
    fetcher.served[0].1 = other.manifest.clone();
    fetcher
        .served
        .push((sha256(&other.blobs[0]), other.blobs[0].clone()));
    let reason = refused("toolchain-manifest", &supply);
    assert!(reason.contains(&sha256(&other.manifest)), "{reason}");
}

#[test]
fn a_bundle_that_cannot_be_fetched_or_has_another_shape_is_refused() {
    let mut supply = accepted_supply(python_bundle());
    Arc::get_mut(&mut supply.fetcher).unwrap().error = Some("no route to registry".to_owned());
    let reason = refused("toolchain-fetch", &supply);
    assert!(reason.contains("no route to registry"), "{reason}");

    let mut supply = accepted_supply(python_bundle());
    Arc::get_mut(&mut supply.fetcher).unwrap().served.pop();
    refused("toolchain-no-layer", &supply);

    let two = Bundle::new(&[(GZIP_LAYER, b"one"), (GZIP_LAYER, b"two")]);
    let reason = refused("toolchain-two-layers", &accepted_supply(two));
    assert!(reason.contains("2 layers"), "{reason}");

    let zstd = Bundle::new(&[("application/vnd.oci.image.layer.v1.tar+zstd", b"x")]);
    let reason = refused("toolchain-zstd", &accepted_supply(zstd));
    assert!(reason.contains("tar+zstd"), "{reason}");

    // A digest is part of a file name; one that leads elsewhere is never opened.
    let mut escape = python_bundle();
    escape.manifest = String::from_utf8(escape.manifest)
        .unwrap()
        .replace(&sha256(ARCHIVE), "sha256:../../../../kvm")
        .into_bytes();
    let reason = refused("toolchain-path", &accepted_supply(escape));
    assert!(reason.contains("is not a sha256 digest"), "{reason}");

    let mut index = python_bundle();
    index.manifest = br#"{"schemaVersion":2,"manifests":[]}"#.to_vec();
    let reason = refused("toolchain-index", &accepted_supply(index));
    assert!(reason.contains("one image"), "{reason}");
}

#[test]
fn a_secret_value_in_the_reason_is_redacted_everywhere() {
    const DUMMY: &str = "dummy-secret-0000";
    let dir = TempDir::new("toolchain-redact");
    let runtime = FakeRuntime::new(Script::default());
    let mut supply = accepted_supply(python_bundle());
    Arc::get_mut(&mut supply.fetcher).unwrap().error = Some(format!("bad token {DUMMY}"));
    let mut req = python_request(&dir, &supply);
    req.policy.profiles = vec!["llm-anthropic".to_owned()];
    req.secrets.env = HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)]);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::ToolchainRejected);
    let events = std::fs::read_to_string(outcome.events_file.as_ref().unwrap()).unwrap();
    let output = format!("{events}\n{}", outcome.summary_json());
    assert!(!output.contains(DUMMY), "{output}");
    assert!(output.contains("bad token [redacted:"), "{output}");
}

#[test]
fn an_image_with_login_state_gets_no_toolchain_either() {
    // INV-24: the image is scanned before anything is copied in.
    let dir = TempDir::new("toolchain-login-state");
    let runtime = FakeRuntime::new(Script {
        login_state: Ok(vec!["/root/.claude/.credentials.json".to_owned()]),
        ..Script::default()
    });
    let supply = accepted_supply(python_bundle());

    let outcome = run(python_request(&dir, &supply), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::LoginStateFound);
    let calls = calls(&runtime);
    assert!(
        !calls.iter().any(|call| call.starts_with("copy_in")),
        "{calls:?}"
    );
}

#[test]
fn a_dev_image_does_not_loosen_the_check_of_a_toolchain() {
    // INV-04: there is no development exception for bundles.
    let dir = TempDir::new("toolchain-dev-image");
    let runtime = FakeRuntime::new(Script::default());
    let supply = toolchain_supply(
        python_bundle(),
        Arc::new(FakeVerifier::rejecting("no matching signatures")),
    );
    let mut req = python_request(&dir, &supply);
    req.image.choice = ImageChoice::Dev("microbox-claude:dev".to_owned());

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::ToolchainRejected);
    assert!(!runtime.started());
}

#[test]
fn what_a_killed_run_fetched_is_removed_by_the_next_run_whatever_it_asks_for() {
    // INV-42, also for a run without a toolchain. A directory whose lock file nobody holds is a leftover; one of a live run is not.
    let dir = TempDir::new("toolchain-leftover");
    let parent = dir.path().join("state/toolchains");
    let (dead, live) = (
        "20261201T221500Z-3f9a0c1d2e4b5a69",
        "20261201T221500Z-3f9a0c1d2e4b5a70",
    );
    for id in [dead, live] {
        std::fs::create_dir_all(parent.join(id).join("0/blobs")).unwrap();
    }
    std::fs::write(parent.join(format!("{dead}.lock")), "").unwrap();
    let held = microbox::OwnerLock::create(&parent.join(format!("{live}.lock"))).unwrap();

    let outcome = run(
        request(&dir, kvm_present(&dir)),
        &FakeRuntime::new(Script::default()),
    );

    assert_eq!(outcome.exit_code(), ExitCode::Success);
    assert!(!parent.join(dead).exists());
    assert!(!parent.join(format!("{dead}.lock")).exists());
    assert!(parent.join(live).join("0/blobs").exists());
    held.release().unwrap();
}

#[test]
fn copying_a_toolchain_is_held_to_the_setup_limit() {
    // INV-40.
    let dir = TempDir::new("toolchain-limit");
    let runtime = FakeRuntime::new(Script {
        setup_hang: Some(SetupHang::CopyInToolchain),
        ..Script::default()
    });
    let mut req = python_request(&dir, &accepted_supply(python_bundle()));
    req.limits.setup = std::time::Duration::from_millis(300);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    assert!(runtime.destroyed());
    assert!(!calls(&runtime).contains(&"exec".to_owned()));
}

/// Runs with `policy` as the project policy of the base commit and `caller`'s toolchains.
fn run_with_policy(label: &str, policy: &str, caller: &[&str]) -> (RunStatus, Vec<String>) {
    let dir = TempDir::new(label);
    let runtime = FakeRuntime::new(Script::default());
    let mut req = python_request(&dir, &accepted_supply(python_bundle()));
    req.policy.base = Some(base_commit_with_policy(&dir, policy));
    req.policy.toolchains = caller.iter().map(|t| toolchain(t)).collect();
    let outcome = run(req, &runtime);
    (outcome.status, calls(&runtime))
}

const PICKS_PYTHON: &str = r#"toolchains.python = { version = "3.13.18", reason = "tests" }"#;

#[test]
fn a_project_policy_picks_a_toolchain_by_name_and_version_with_a_reason() {
    for caller in [&[][..], &[PYTHON]] {
        let (status, calls) = run_with_policy("toolchain-project", PICKS_PYTHON, caller);
        assert_eq!(status, RunStatus::Succeeded);
        assert_eq!(calls[2], "copy_in python@3.13.18");
        assert_eq!(calls[3], "copy_in", "copied twice");
    }
}

#[test]
fn a_project_policy_cannot_bring_its_own_toolchain() {
    // INV-04, INV-12: nothing but a name, a version and a reason, and only what is pinned.
    let digest = sha256(b"x");
    for (policy, expected) in [
        (
            r#"toolchains.python = { version = "3.13.18" }"#.to_owned(),
            "non-empty `reason`",
        ),
        (
            r#"toolchains.python = { reason = "tests" }"#.to_owned(),
            "needs `version`",
        ),
        (
            r#"toolchains.python = "3.13.18""#.to_owned(),
            "invalid type",
        ),
        (
            r#"toolchains.python = { version = "3.13.18", reason = "x", image = "ghcr.io/a/b" }"#
                .to_owned(),
            "unknown field `image`",
        ),
        (
            r#"toolchains.python = { version = "../../etc", reason = "x" }"#.to_owned(),
            "not an exact version",
        ),
        (
            r#"toolchains."ghcr.io/a/b" = { version = "1", reason = "x" }"#.to_owned(),
            "toolchain name",
        ),
    ] {
        let (status, calls) = run_with_policy("toolchain-own", &policy, &[]);
        assert_eq!(status.exit_code(), ExitCode::PolicyRejected, "{policy}");
        let error = status.error().unwrap();
        assert!(error.contains(expected), "{policy}: {error}");
        assert_eq!(calls, Vec::<String>::new());
    }
    assert!(Toolchain::parse(&format!("python@{digest}")).is_err());

    let unknown = r#"toolchains.cobol = { version = "85", reason = "x" }"#;
    let (status, calls) = run_with_policy("toolchain-unknown", unknown, &[]);
    assert_eq!(status.exit_code(), ExitCode::ToolchainRejected);
    assert_eq!(calls, Vec::<String>::new());
}

#[test]
fn the_caller_and_the_project_policy_cannot_pick_two_versions_of_a_toolchain() {
    let (status, _) = run_with_policy("toolchain-two", PICKS_PYTHON, &["python@3.12.1"]);
    assert_eq!(status.exit_code(), ExitCode::PolicyRejected);
    let error = status.error().unwrap();
    assert!(error.contains("`python@3.12.1`"), "{error}");
    assert!(error.contains("`python@3.13.18`"), "{error}");
}

#[test]
fn a_toolchain_is_a_plain_name_and_an_exact_version() {
    let python = Toolchain::parse(PYTHON).unwrap();
    assert_eq!((python.name(), python.version()), ("python", "3.13.18"));
    assert_eq!(python.to_string(), PYTHON);
    for bad in [
        "python",
        "@3.13.18",
        "python@",
        "Python@3.13.18",
        "py/thon@3.13.18",
        "..@3.13.18",
        "python@..",
        "python@3..13",
        "python@3.13/18",
        "python@3.13.18 ",
        "python@>=3.13",
        "python@3.13.18@sha256",
        "-python@3.13.18",
    ] {
        assert!(Toolchain::parse(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn a_pinned_toolchains_file_with_a_tag_a_foreign_name_or_unknown_keys_is_rejected() {
    let digest = sha256(b"x");
    let file = |name: &str, version: &str, reference: &str| {
        format!(r#"{{"commit":null,"toolchains":{{"{name}":{{"{version}":"{reference}"}}}}}}"#)
    };
    let good = format!("ghcr.io/pmkdev/microbox-toolchain-python@{digest}");
    let pinned = PinnedToolchains::from_json(&file("python", "3.13.18", &good)).unwrap();
    assert_eq!(
        pinned
            .available()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [PYTHON]
    );
    for bad in [
        file(
            "python",
            "3.13.18",
            "ghcr.io/pmkdev/microbox-toolchain-python:main",
        ),
        file("rust", "1.89.0", &good),
        file("python", "../x", &good),
        file(
            "python",
            "3.13.18",
            &format!("ghcr.io/pmkdev/microbox-claude@{digest}"),
        ),
        r#"{"commit":null,"toolchains":{},"verify":false}"#.to_owned(),
        r#"{"commit":null}"#.to_owned(),
    ] {
        assert!(PinnedToolchains::from_json(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn the_builtin_pinned_toolchains_file_is_valid() {
    // Empty until images.yml has published the bundles on main for the first time.
    PinnedToolchains::builtin().unwrap();
}

#[test]
fn cosign_fetches_a_bundle_with_fixed_arguments_and_its_failure_is_reported() {
    let dir = TempDir::new("toolchain-cosign");
    let program = dir.path().join("cosign");
    let args = dir.path().join("args");
    let bundle = ImageRef::parse(&python_bundle().reference()).unwrap();
    let fetch = |exit: i32| {
        write_executable(
            &program,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho 'Error: no such image' >&2\nexit {exit}\n",
                args.display()
            ),
        );
        CosignFetcher::with_program(&program).fetch(&bundle, Path::new("/scratch/0"))
    };

    fetch(0).unwrap();
    assert_eq!(
        std::fs::read_to_string(&args).unwrap(),
        format!("save\n--timeout\n10m\n--dir\n/scratch/0\n--\n{bundle}\n")
    );
    let error = fetch(1).unwrap_err().to_string();
    assert!(error.contains("no such image"), "{error}");
    let missing = CosignFetcher::with_program(dir.path().join("missing"));
    assert!(missing.fetch(&bundle, Path::new("/scratch/0")).is_err());
}
