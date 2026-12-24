//! The pinned, published toolchain bundles in a real box (ADR-0013, INV-04): `microbox::run`
//! with the pins of `images/toolchain-digests.json`, the real signature check and the download
//! from the registry, as in the CLI. `run_l2.rs` covers what does not need a published bundle.
//!
//! Besides KVM and microsandbox it needs `curl` and the network: it brings its own `cosign`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use microbox::{
    AgentCommand, BaseCommit, CosignFetcher, CosignVerifier, DEFAULT_HOOK_TIMEOUT, ImageChoice,
    ImageRef, ImageRequest, ImageVerifier, KvmProbe, Limits, PinnedImages, PinnedToolchains,
    PolicyRequest, RunRequest, RunStatus, SIGNATURE_IDENTITY, SecretProviders, SignatureIdentity,
    Toolchain, ToolchainRejection, ToolchainSupply, WorkspaceRequest, run,
};
use microbox_microsandbox::MicrosandboxRuntime;
use serde_json::Value;

use super::{git, one_box_at_a_time, require_kvm, temp_dir};

const PYTHON_VERSION: &str = "3.13.18";
/// What `images.yml` runs against the bundle before it publishes it.
const PYTHON_SMOKE: &str = include_str!("../../../../images/toolchains/python-3.13/smoke.sh");

/// The CLI image of release v0.1.0 (digest from its release notes): signed by this repository's
/// `release.yml`, so by a real identity that is not [`SIGNATURE_IDENTITY`].
const SIGNED_BY_THE_RELEASE: &str = "ghcr.io/pmkdev/microbox-cli@sha256:63fdf7aeb518ef3c126ced1e5dd71baea9422b5777138197506e9d4e846dec5a";
const RELEASE_IDENTITY: SignatureIdentity = SignatureIdentity::new(
    "https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/v0.1.0",
    "https://token.actions.githubusercontent.com",
);

/// Version and SHA-256 of `cosign-linux-amd64`, the ones the `cosign-installer` action of the
/// other L2 jobs installs. Raise them by hand together with that action.
const COSIGN_VERSION: &str = "v3.1.5";
const COSIGN_SHA256: &str = "912502def4baf810eaf36b210a4f51e1da214f9f6d664e2a9a2154cfc67ee0d6";

/// Downloads cosign to `$1` and writes `$1/anonymous`, which runs it in an empty home. A shell
/// does all the writing: a test thread that forks while this process still has a program open
/// for writing would make starting that program fail.
const FETCH_COSIGN: &str = r#"
rm -rf "$1" && mkdir -p "$1/home" && cd "$1"
curl --fail --silent --show-error --location --retry 3 --output cosign \
    "https://github.com/sigstore/cosign/releases/download/$2/cosign-linux-amd64"
echo "$3  cosign" | sha256sum --check --strict
printf '#!/bin/sh\nHOME="%s/home" exec "%s/cosign" "$@"\n' "$1" "$1" > anonymous
chmod +x cosign anonymous
"#;

/// The real cosign without the host's registry logins: a bundle that is not public must fail
/// here also on a host that could read it.
fn cosign() -> &'static Path {
    static COSIGN: OnceLock<PathBuf> = OnceLock::new();
    COSIGN.get_or_init(|| {
        // One place below `target/`, so that repeated runs leave one copy.
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cosign");
        let fetched = Command::new("sh")
            .args(["-euc", FETCH_COSIGN, "sh"])
            .arg(&dir)
            .args([COSIGN_VERSION, COSIGN_SHA256])
            .status()
            .unwrap();
        assert!(fetched.success(), "cannot fetch cosign {COSIGN_VERSION}");
        dir.join("anonymous")
    })
}

fn verifier() -> CosignVerifier {
    CosignVerifier::with_program(cosign())
}

/// The reference this repository pins for the Python bundle.
fn pinned_python() -> ImageRef {
    let pins: Value =
        serde_json::from_str(include_str!("../../../../images/toolchain-digests.json")).unwrap();
    let reference = pins["toolchains"]["python"][PYTHON_VERSION]
        .as_str()
        .unwrap_or_else(|| {
            panic!("images/toolchain-digests.json pins no python {PYTHON_VERSION} yet")
        });
    ImageRef::parse(reference).unwrap()
}

/// How a run ended.
struct PythonRun {
    status: RunStatus,
    /// Empty without one.
    patch: String,
    events: Vec<Value>,
    /// The state directory gets its `boxes` when the first box is recorded, and keeps it.
    started_a_box: bool,
}

/// Runs the Python bundle's smoke test as the agent of an offline box, with `<name>@3.13.18` from
/// `pinned`.
fn run_python(name: &str, pinned: PinnedToolchains) -> PythonRun {
    require_kvm();
    let supply = ToolchainSupply {
        pinned,
        verifier: Arc::new(verifier()),
        fetcher: Arc::new(CosignFetcher::with_program(cosign())),
    };
    let task = format!(
        "set -- {PYTHON_VERSION}\n{PYTHON_SMOKE}
command -v python3 > python.txt
python3 -c 'import platform; print(platform.python_version())' >> python.txt
python3 - <<'PY'
import urllib.request
try:
    urllib.request.urlopen('https://example.org/', timeout=10)
except OSError:
    pass
else:
    raise SystemExit('the box is not offline')
PY
"
    );
    let _one_box = one_box_at_a_time();
    let dir = temp_dir("published-bundle");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "base readme\n").unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);

    let outcome = run(
        RunRequest {
            task: AgentCommand::new(&task),
            policy: PolicyRequest {
                toolchains: vec![Toolchain::new(name, PYTHON_VERSION).unwrap()],
                ..PolicyRequest::default()
            },
            events_dir: dir.join("events"),
            kvm: KvmProbe::default(),
            secrets: SecretProviders::default(),
            hook_timeout: DEFAULT_HOOK_TIMEOUT,
            state_dir: dir.join("state"),
            limits: Limits::default(),
            workspace: WorkspaceRequest {
                base: BaseCommit {
                    repo,
                    rev: "HEAD".to_owned(),
                },
                worktrees_dir: dir.join("worktrees"),
            },
            image: ImageRequest {
                choice: ImageChoice::Pinned("microbox-base".to_owned()),
                pinned: PinnedImages::builtin().unwrap(),
                verifier: Arc::new(verifier()),
                ci: true,
            },
            toolchains: supply,
            packages: None,
        },
        &MicrosandboxRuntime::new().unwrap(),
    );
    let events = std::fs::read_to_string(outcome.events_file.unwrap()).unwrap();
    println!("{events}");
    let patch = outcome
        .patch_file
        .map(|file| std::fs::read_to_string(file).unwrap())
        .unwrap_or_default();
    let started_a_box = dir.join("state/boxes").exists();
    std::fs::remove_dir_all(&dir).unwrap();
    let events = events
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    PythonRun {
        status: outcome.status,
        patch,
        events,
        started_a_box,
    }
}

fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

#[test]
fn the_pinned_published_python_bundle_runs_offline_in_a_box() {
    let pinned = pinned_python();
    let PythonRun {
        status,
        patch,
        events,
        started_a_box,
    } = run_python("python", PinnedToolchains::builtin().unwrap());

    assert_eq!(status, RunStatus::Succeeded);
    assert!(started_a_box);
    for line in [
        "+/opt/microbox/toolchains/python/3.13.18/bin/python3",
        "+3.13.18",
    ] {
        assert!(patch.lines().any(|l| l == line), "{line} is not in {patch}");
    }
    let verified = of_type(&events, "toolchain_verified");
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0]["bundle"], pinned.to_string());
    assert_eq!(verified[0]["identity"], SIGNATURE_IDENTITY.identity());
    assert_eq!(of_type(&events, "toolchain_copied").len(), 1);
    // The box was offline: the one request the task made is a denial.
    assert!(
        of_type(&events, "denial")
            .iter()
            .any(|e| e["kind"] == "dns" && e["destination"] == "example.org"),
        "no DNS denial for example.org"
    );
}

/// What makes the test above fail: the same run, with a pin nobody published and with a package
/// the registry denies to a reader without a login.
#[test]
fn a_wrong_pin_or_a_bundle_that_is_not_public_ends_the_run_before_a_box_starts() {
    let pinned = pinned_python();
    // Registry, network and cosign work, so what follows is about the reference alone.
    verifier().verify(&pinned, &SIGNATURE_IDENTITY).unwrap();

    let digest = pinned.digest();
    let (start, last) = digest.split_at(digest.len() - 1);
    let wrong = format!("{start}{}", if last == "0" { "1" } else { "0" });
    for (name, digest, reason) in [
        ("python", wrong.as_str(), "no signatures found"),
        ("not-public", digest, "DENIED"),
    ] {
        let pins = PinnedToolchains::from_json(&format!(
            r#"{{"toolchains": {{"{name}": {{"{PYTHON_VERSION}":
                "ghcr.io/pmkdev/microbox-toolchain-{name}@{digest}"}}}}}}"#
        ))
        .unwrap();
        let PythonRun {
            status,
            events,
            started_a_box,
            ..
        } = run_python(name, pins);
        assert!(
            matches!(
                &status,
                RunStatus::ToolchainRejected(ToolchainRejection::SignatureInvalid {
                    reason: found,
                    ..
                }) if found.contains(reason)
            ),
            "{name}@{digest}: {status:?}"
        );
        assert_eq!(of_type(&events, "toolchain_rejected").len(), 1);
        assert!(of_type(&events, "toolchain_verified").is_empty());
        assert!(!started_a_box, "{name}@{digest} started a box");
    }
}

/// INV-04, from both sides: the pinned bundle under an identity that did not sign it, and an
/// artefact another workflow of this repository did sign under the identity every run insists on.
#[test]
fn a_bundle_signed_by_another_identity_is_refused_by_the_real_signature_check() {
    let bundle = pinned_python();
    let cosign = verifier();
    let refused = |image: &ImageRef, identity: &SignatureIdentity| {
        let refusal = cosign.verify(image, identity).unwrap_err().to_string();
        println!("{image} for {}: {refusal}", identity.identity());
        assert!(
            refusal.contains("failed to verify certificate identity"),
            "refused for another reason than the identity: {refusal}"
        );
    };

    cosign.verify(&bundle, &SIGNATURE_IDENTITY).unwrap();
    let issuer = SIGNATURE_IDENTITY.issuer();
    for other in [
        RELEASE_IDENTITY,
        SignatureIdentity::new(
            "https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/not-main",
            issuer,
        ),
        SignatureIdentity::new(SIGNATURE_IDENTITY.identity(), "https://accounts.google.com"),
    ] {
        refused(&bundle, &other);
    }

    let release = ImageRef::parse(SIGNED_BY_THE_RELEASE).unwrap();
    cosign.verify(&release, &RELEASE_IDENTITY).unwrap();
    refused(&release, &SIGNATURE_IDENTITY);
}
