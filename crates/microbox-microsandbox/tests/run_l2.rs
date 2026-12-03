//! L2: `microbox::run` with the real microsandbox adapter and the published, signed microbox
//! images (INV-02 stays fully on: pinned digest plus cosign identity check, no `--dev-image`).
//! Needs KVM, microsandbox 0.8.4 and `cosign`, and fails without them (INV-01).
//!
//! These tests need `images/image-digests.json` to pin `microbox-base`; without it every test
//! fails with that message. CI: the `run-l2` job of `.github/workflows/l2.yml`.
//! Run: `cargo test -p microbox-microsandbox --features l2 --test run_l2 -- --test-threads=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use microbox::{
    AgentCommand, BaseCommit, CosignVerifier, DEFAULT_HOOK_TIMEOUT, HostEnv, ImageChoice,
    ImageRequest, ImageVerifier, KvmProbe, LimitKind, Limits, PinnedImages, PolicyRequest,
    RunOutcome, RunRequest, RunStatus, SIGNATURE_IDENTITY, SecretProviders, SignatureIdentity,
    WorkspaceRequest, run,
};
use microbox_microsandbox::MicrosandboxRuntime;

const IMAGE: &str = "microbox-base";
const SECRET_VALUE: &str = "dummy-secret-0000-l2-run";

fn require_kvm() {
    let kvm = Path::new("/dev/kvm");
    assert!(
        kvm.exists(),
        "/dev/kvm is missing: L2 tests need KVM and fail without it (INV-01, ADR-0007)"
    );
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(kvm)
        .unwrap_or_else(|e| panic!("/dev/kvm is not usable ({e}): L2 needs KVM (INV-01)"));
}

fn pinned() -> PinnedImages {
    let pinned = PinnedImages::builtin().unwrap();
    assert!(
        pinned.get(IMAGE).is_some(),
        "images/image-digests.json pins no `{IMAGE}` yet: run()-level L2 tests need the \
         published, signed microbox images (INV-02). Pin the digests from the first `images` \
         publish on main."
    );
    pinned
}

struct Dir(PathBuf);

impl Dir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "microbox-run-l2-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@invalid"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn repo(dir: &Dir) -> PathBuf {
    let repo = dir.0.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("README.md"), "base readme\n").unwrap();
    std::fs::write(repo.join("src/lib.rs"), "a\nb\n").unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    repo
}

fn request(dir: &Dir, task: &str, profiles: &[&str]) -> RunRequest {
    request_in(&dir.0, &repo(dir), task, profiles)
}

/// A request whose events, state and worktrees live in `dir`, with the base commit `HEAD` of
/// `repo`.
fn request_in(dir: &Path, repo: &Path, task: &str, profiles: &[&str]) -> RunRequest {
    RunRequest {
        task: AgentCommand::new(task),
        policy: PolicyRequest {
            profiles: profiles.iter().map(|p| (*p).to_owned()).collect(),
            ..PolicyRequest::default()
        },
        events_dir: dir.join("events"),
        kvm: KvmProbe::default(),
        secrets: SecretProviders {
            env: HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", SECRET_VALUE)]),
            ..SecretProviders::default()
        },
        hook_timeout: DEFAULT_HOOK_TIMEOUT,
        state_dir: dir.join("state"),
        limits: Limits::default(),
        workspace: WorkspaceRequest {
            base: BaseCommit {
                repo: repo.to_path_buf(),
                rev: "HEAD".to_owned(),
            },
            worktrees_dir: dir.join("worktrees"),
        },
        image: ImageRequest {
            choice: ImageChoice::Pinned(IMAGE.to_owned()),
            pinned: pinned(),
            verifier: Arc::new(CosignVerifier::new()),
            ci: std::env::var_os("CI").is_some(),
        },
    }
}

fn run_l2(request: RunRequest) -> RunOutcome {
    require_kvm();
    let runtime = MicrosandboxRuntime::new().unwrap();
    let outcome = run(request, &runtime);
    if let Some(file) = &outcome.events_file {
        println!("{}", std::fs::read_to_string(file).unwrap_or_default());
        export_events(file);
    }
    outcome
}

/// With `MICROBOX_L2_EVENTS_OUT` set (CI), keeps a copy of a run's event file there for the job
/// summary and the uploaded artefact; the test directories are removed after each test.
fn export_events(file: &Path) {
    let Some(out) = std::env::var_os("MICROBOX_L2_EVENTS_OUT").filter(|o| !o.is_empty()) else {
        return;
    };
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    if let Some(name) = file.file_name() {
        let _ = std::fs::copy(file, out.join(name));
    }
}

fn events(outcome: &RunOutcome) -> Vec<serde_json::Value> {
    std::fs::read_to_string(outcome.events_file.as_ref().unwrap())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn a_successful_agent_hands_back_its_change_as_a_patch_and_the_host_repo_is_untouched() {
    let dir = Dir::new("patch");
    let request = request(
        &dir,
        "echo changed > README.md && echo new > src/new.rs && id -un > whoami.txt",
        &[],
    );
    let repo = request.workspace.base.repo.clone();
    let outcome = run_l2(request);
    assert_eq!(outcome.status, RunStatus::Succeeded, "{:?}", outcome.status);
    let patch = std::fs::read_to_string(outcome.patch_file.as_ref().unwrap()).unwrap();
    assert!(patch.contains("+changed"), "{patch}");
    assert!(patch.contains("src/new.rs"), "{patch}");
    // The agent ran as the unprivileged user (entrypoint).
    assert!(patch.contains("+agent"), "{patch}");
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "base readme\n"
    );
    assert!(!repo.join("src/new.rs").exists());
}

#[test]
fn a_failing_agent_keeps_its_exit_code_and_yields_no_patch() {
    let dir = Dir::new("fail");
    let outcome = run_l2(request(&dir, "echo x > README.md; exit 7", &[]));
    assert_eq!(outcome.status, RunStatus::AgentFailed { exit_code: 7 });
    assert!(outcome.patch_file.is_none());
}

#[test]
fn an_offline_box_records_the_denied_lookup_as_an_event() {
    let dir = Dir::new("offline");
    let outcome = run_l2(request(
        &dir,
        "curl -sS -m 10 -o /dev/null https://example.com/ && exit 1; exit 0",
        &[],
    ));
    assert_eq!(outcome.status, RunStatus::Succeeded, "{:?}", outcome.status);
    assert!(
        events(&outcome).iter().any(|e| e["type"] == "denial"
            && e["kind"] == "dns"
            && e["destination"] == "example.com"),
        "no DNS denial event for example.com"
    );
}

#[test]
fn the_guest_sees_only_the_placeholder_and_no_value_survives_the_run() {
    // INV-20 as the agent sees it: through the entrypoint, as user `agent`. The variable holds
    // a placeholder, no environment the agent can read holds the value (a grep that cannot
    // read a file exits 2, which never counts as clean; /proc/1/environ, root's, is covered
    // as root by the contract test). Each failure has its own exit code.
    let dir = Dir::new("secret");
    let outcome = run_l2(request(
        &dir,
        &format!(
            r#"[ "$(id -un)" = agent ] || exit 11
               case "$CLAUDE_CODE_OAUTH_TOKEN" in
                 microbox-placeholder-claude_code_oauth_token-*) ;;
                 *) exit 12 ;;
               esac
               env | grep -q -F '{SECRET_VALUE}' && exit 13
               grep -q -a -F "$CLAUDE_CODE_OAUTH_TOKEN" /proc/self/environ || exit 14
               grep -q -a -F '{SECRET_VALUE}' /proc/self/environ
               [ $? -eq 1 ] || exit 15
               for f in /proc/[0-9]*/environ; do
                 [ -r "$f" ] || continue
                 grep -q -a -F '{SECRET_VALUE}' "$f" 2>/dev/null && exit 16
               done
               exit 0"#
        ),
        &["llm-anthropic"],
    ));
    assert_eq!(outcome.status, RunStatus::Succeeded, "{:?}", outcome.status);
    assert!(
        !events(&outcome)
            .iter()
            .any(|e| e["type"] == "login_state_found"),
        "the signed base image holds login state (INV-24)"
    );
    assert_no_secret_residue(&dir);
}

/// Set in the child process of [`no_secret_value_survives_a_killed_cli`]: the directory its
/// run uses.
const CRASH_CHILD: &str = "MICROBOX_L2_CRASH_CHILD";

/// INV-23 after a CLI crash: a run is killed (SIGKILL) while its agent runs, so nothing of it
/// cleans up. Its box record is removed as well, as when the CLI dies between starting the box
/// and recording it: only the runtime's own leftover detection can find the box home then. The
/// next run must destroy that home (with the secret value in its catalog) and the worktree
/// before it starts its own box.
///
/// The killed run is this same test binary, started again with only this test selected and
/// [`CRASH_CHILD`] set: in that process the test runs the doomed run instead.
#[test]
fn no_secret_value_survives_a_killed_cli() {
    if let Some(child_dir) = std::env::var_os(CRASH_CHILD) {
        let dir = PathBuf::from(child_dir);
        let outcome = run_l2(request_in(
            &dir,
            &dir.join("repo"),
            "sleep 600",
            &["llm-anthropic"],
        ));
        panic!("the doomed run was not killed: {:?}", outcome.status);
    }
    require_kvm();
    let dir = Dir::new("secret-crash");
    let repo = repo(&dir);
    let msb_home = msb_home();

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "no_secret_value_survives_a_killed_cli",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CRASH_CHILD, &dir.0)
        .spawn()
        .unwrap();
    // Wait until the doomed run's box is up and recorded, i.e. its agent runs.
    let records = dir.0.join("state").join("boxes");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let record = loop {
        let found = std::fs::read_dir(&records).ok().and_then(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|x| x == "box"))
        });
        if let Some(record) = found {
            break record;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("the doomed run ended on its own: {status}");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the doomed run did not start its box"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    // Let the agent start (the record is written right after the box started).
    std::thread::sleep(std::time::Duration::from_secs(5));
    child.kill().unwrap();
    child.wait().unwrap();

    let box_id = std::fs::read_to_string(&record).unwrap();
    let home = microbox_microsandbox::box_home(&msb_home, box_id.trim());
    std::fs::remove_file(&record).unwrap();
    // Positive control: the killed run left its home behind, with the value in it.
    assert!(home.exists(), "the killed run left no box home");
    assert!(
        !grep_secret(&[&home]).is_empty(),
        "the residue check has no positive control: the value is not in {}",
        home.display()
    );
    let leftover_worktrees: Vec<PathBuf> = std::fs::read_dir(dir.0.join("worktrees"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(
        leftover_worktrees.len(),
        1,
        "the killed run left no worktree"
    );

    let outcome = run_l2(request_in(&dir.0, &repo, "true", &["llm-anthropic"]));

    assert_eq!(outcome.status, RunStatus::Succeeded, "{:?}", outcome.status);
    assert!(
        !home.exists(),
        "the killed run's box home survived the next run"
    );
    assert!(
        !microbox_microsandbox::box_lock(&msb_home, box_id.trim()).exists(),
        "the killed run's lock file survived the next run"
    );
    assert!(
        !leftover_worktrees[0].exists(),
        "the killed run's worktree survived the next run"
    );
    let worktrees = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&worktrees.stdout)
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count(),
        1,
        "the killed run's worktree is still registered"
    );
    assert_no_secret_residue(&dir);
}

/// INV-23: no file under the microsandbox home (every box home, catalog databases with their
/// WAL and SHM files, logs, image cache) or the run's directories holds the secret value.
fn assert_no_secret_residue(dir: &Dir) {
    let found = grep_secret(&[&msb_home(), &dir.0]);
    assert!(
        found.is_empty(),
        "secret value on disk after the run (INV-23): {found}"
    );
}

fn msb_home() -> PathBuf {
    std::env::var_os("MSB_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".microsandbox"))
}

/// The files under `paths` that hold the secret value, one per line.
fn grep_secret(paths: &[&Path]) -> String {
    let output = Command::new("grep")
        .args(["-r", "-l", "-a", "-F", SECRET_VALUE])
        .args(paths)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn no_secret_value_survives_a_run_stopped_by_the_wall_clock_limit() {
    let dir = Dir::new("secret-limit");
    let mut request = request(&dir, "sleep 600", &["llm-anthropic"]);
    request.limits.wall_clock = std::time::Duration::from_secs(20);
    let outcome = run_l2(request);
    assert_eq!(
        outcome.status,
        RunStatus::LimitReached(LimitKind::WallClock),
        "{:?}",
        outcome.status
    );
    assert_no_secret_residue(&dir);
}

#[test]
fn a_box_that_is_not_ready_within_the_setup_limit_is_destroyed_without_residue() {
    // #24: no real box start takes less than a millisecond, so the setup limit ends the run
    // before the workspace goes in or the agent starts. That an interrupted copy-in returns
    // is pinned by the contract test.
    let dir = Dir::new("secret-setup");
    let mut request = request(&dir, "true", &["llm-anthropic"]);
    request.limits.setup = std::time::Duration::from_millis(1);
    let outcome = run_l2(request);
    assert_eq!(
        outcome.status,
        RunStatus::LimitReached(LimitKind::Setup),
        "{:?}",
        outcome.status
    );
    let events = events(&outcome);
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "limit_reached" && e["limit"] == "setup"),
        "{events:?}"
    );
    assert_no_secret_residue(&dir);
}

#[test]
fn no_secret_value_survives_a_failed_agent() {
    let dir = Dir::new("secret-fail");
    let outcome = run_l2(request(&dir, "exit 9", &["llm-anthropic"]));
    assert_eq!(outcome.status, RunStatus::AgentFailed { exit_code: 9 });
    assert_no_secret_residue(&dir);
}

#[test]
fn no_secret_value_survives_a_rejected_patch() {
    let dir = Dir::new("secret-reject");
    let outcome = run_l2(request(&dir, "ln -s /etc escape", &["llm-anthropic"]));
    assert!(
        matches!(outcome.status, RunStatus::PatchRejected(_)),
        "{:?}",
        outcome.status
    );
    assert_no_secret_residue(&dir);
}

/// alpine 3.24.3, the plain public image the contract test boots (see `tests/contract.rs`):
/// pinned by digest, but carrying no cosign signature at all.
const UNSIGNED_IMAGE: &str = "docker.io/library/alpine@sha256:be2656061b536c1883c4034790e21d0a09c5aaaf51968b89368a3c0371ea2c9a";

#[test]
fn an_unsigned_image_is_refused_by_the_real_signature_check() {
    // INV-02: a pinned digest is not enough; without a signature of the release workflow the
    // run starts no box and ends with image_rejected (exit 9).
    let dir = Dir::new("unsigned");
    let mut request = request(&dir, "true", &[]);
    request.image.pinned = PinnedImages::from_json(&format!(
        r#"{{"images": {{"alpine": "{UNSIGNED_IMAGE}"}}}}"#
    ))
    .unwrap();
    request.image.choice = ImageChoice::Pinned("alpine".to_owned());

    let outcome = run_l2(request);

    assert!(
        matches!(outcome.status, RunStatus::ImageRejected(_)),
        "{:?}",
        outcome.status
    );
    assert_eq!(outcome.exit_code().code(), 9);
    let events = events(&outcome);
    let rejected: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "image_rejected")
        .collect();
    assert_eq!(rejected.len(), 1, "{events:?}");
    assert_eq!(rejected[0]["image"], "alpine");
    assert!(
        !events.iter().any(|e| e["type"] == "image_verified"),
        "{events:?}"
    );
    let boxes = std::fs::read_dir(dir.0.join("state").join("boxes"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(boxes, 0, "a box was recorded for a refused image");
}

#[test]
fn the_published_image_is_refused_for_any_other_signature_identity() {
    // INV-02, wrong identity: the published microbox-base image is signed, but only a signature
    // of this repository's images.yml on main counts. The same image, checked by the real
    // cosign against another workflow, another ref or another issuer, is refused. `run()`
    // always checks SIGNATURE_IDENTITY; this exercises the verifier it uses with it.
    let image = pinned().get(IMAGE).unwrap().clone();
    let verifier = CosignVerifier::new();

    verifier
        .verify(&image, &SIGNATURE_IDENTITY)
        .unwrap_or_else(|e| panic!("positive control: {e}"));

    for other in [
        SignatureIdentity::new(
            "https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/not-main",
            SIGNATURE_IDENTITY.issuer(),
        ),
        SignatureIdentity::new(
            "https://github.com/pmkDev/agent-microbox/.github/workflows/l2.yml@refs/heads/main",
            SIGNATURE_IDENTITY.issuer(),
        ),
        SignatureIdentity::new(SIGNATURE_IDENTITY.identity(), "https://accounts.google.com"),
    ] {
        let result = verifier.verify(&image, &other);
        assert!(result.is_err(), "{other:?} was accepted for {image}");
    }
}
