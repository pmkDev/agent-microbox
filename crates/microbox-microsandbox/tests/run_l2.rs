//! L2: `microbox::run` with the real microsandbox adapter and the published, signed microbox
//! images (INV-02 stays fully on: pinned digest plus cosign identity check, no `--dev-image`).
//! Needs KVM, microsandbox 0.8.7 and `cosign`, for the recorded run also `sudo` without a
//! password and a free port 8443, and fails without them (INV-01).
//!
//! These tests need `images/image-digests.json` to pin `microbox-base`; without it every test
//! fails with that message. CI: the `run-l2` job of `.github/workflows/l2.yml`.
//! Run: `cargo test -p microbox-microsandbox --features l2 --test run_l2 -- --test-threads=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../microbox/tests/support/quiet_git.rs"]
mod quiet_git;
#[path = "support/recorded_run.rs"]
mod recorded_run;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use microbox::{
    AgentCommand, BaseCommit, BundleFetcher, CosignFetcher, CosignVerifier, DEFAULT_HOOK_TIMEOUT,
    HostEnv, ImageChoice, ImageRef, ImageRequest, ImageVerifier, KvmProbe, LimitKind, Limits,
    PinnedImages, PinnedToolchains, PolicyRequest, RunOutcome, RunRequest, RunStatus,
    SIGNATURE_IDENTITY, SecretProviders, SignatureIdentity, Toolchain, ToolchainRejection,
    ToolchainSupply, VerifyError, WorkspaceRequest, run,
};
use microbox_microsandbox::MicrosandboxRuntime;
use quiet_git::quiet_git;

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
    let status = quiet_git()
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
            store: None,
            ci: std::env::var_os("CI").is_some(),
        },
        toolchains: ToolchainSupply {
            pinned: PinnedToolchains::builtin().unwrap(),
            verifier: Arc::new(CosignVerifier::new()),
            fetcher: Arc::new(CosignFetcher::new()),
        },
        packages: None,
        agent: None,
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

/// INV-23 after a crash of the CLI and the runtime at once: a run and its box are killed
/// (SIGKILL) while the agent runs, so nothing of it cleans up. (A runtime that outlives the CLI
/// ends the box and deletes the secret files itself.) The run's box record is removed as well, as
/// when the CLI dies between starting the box and recording it: only the runtime's own leftover
/// detection can find the box home then. The next run must destroy that home (with the secret
/// value in it) and the worktree before it starts its own box.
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
    let boxes = msb_home().join("mb");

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
    let recorded = std::fs::read_to_string(&record).unwrap();
    let box_id = recorded.lines().next().unwrap();
    let home = microbox_microsandbox::box_home(&boxes, box_id);
    // The CLI stands still while the box's processes die, so neither can clean up for the other.
    let cli = child.id().to_string();
    signal("STOP", &cli);
    let runtime: Vec<String> = processes_with_files_in(&home)
        .into_iter()
        .filter(|pid| *pid != cli)
        .collect();
    assert!(!runtime.is_empty(), "no runtime process has the home open");
    for pid in &runtime {
        signal("KILL", pid);
    }
    child.kill().unwrap();
    child.wait().unwrap();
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
        !microbox_microsandbox::box_lock(&boxes, box_id).exists(),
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

fn signal(name: &str, pid: &str) {
    let status = Command::new("kill")
        .args([&format!("-{name}"), pid])
        .status()
        .unwrap();
    assert!(status.success(), "kill -{name} {pid}: {status}");
}

/// The processes that have a file below `dir` open.
fn processes_with_files_in(dir: &Path) -> Vec<String> {
    let open = |pid: &Path| {
        let files = std::fs::read_dir(pid.join("fd")).into_iter().flatten();
        files
            .flatten()
            .any(|f| std::fs::read_link(f.path()).is_ok_and(|to| to.starts_with(dir)))
    };
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter(|p| p.file_name().to_string_lossy().parse::<u32>().is_ok() && open(&p.path()))
        .map(|p| p.file_name().to_string_lossy().into_owned())
        .collect()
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

#[test]
fn every_program_a_task_starts_is_reported_to_the_host_service() {
    // INV-60 from start to end: `run()`, the built-in profile and the published, signed image
    // with the process recorder in it.
    let dir = Dir::new("recorded");
    let forwarder = recorded_run::Forwarder::start(&dir.0);
    let request = request(&dir, recorded_run::TASK, &[recorded_run::PROFILE]);
    let repo = request.workspace.base.repo.clone();
    let (name, script) = recorded_run::SCRIPT;
    std::fs::write(repo.join(name), script).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "script"]);

    let outcome = run_l2(request);

    assert_eq!(added_lines(&outcome, "built.txt"), ["built"]);
    let events = events(&outcome);
    let verified = events.iter().find(|e| e["type"] == "image_verified");
    let image = pinned().get(IMAGE).unwrap().to_string();
    assert_eq!(verified.unwrap()["image"], image);
    forwarder.assert_recorded_the_task();
}

/// Directory of the toolchain bundles built from `images/toolchains/` for this test run, as OCI
/// image layouts: `<name>@<version>/` each. `images/toolchains/build.sh` writes it.
const BUNDLES: &str = "MICROBOX_L2_TOOLCHAINS";

/// Hands out the bundles built from this checkout instead of published ones: of the layouts in
/// this directory, the one that holds the pinned digest.
#[derive(Debug)]
struct LocalBundles(PathBuf);

impl BundleFetcher for LocalBundles {
    fn fetch(&self, bundle: &ImageRef, dir: &Path) -> Result<(), VerifyError> {
        let manifest = Path::new("blobs").join(bundle.digest().replace(':', "/"));
        let layout = entries(&self.0)
            .into_iter()
            .find(|layout| layout.join(&manifest).is_file())
            .ok_or_else(|| VerifyError::new(format!("{bundle} was not built")))?;
        let copied = Command::new("cp").arg("-R").arg(layout).arg(dir).status();
        match copied {
            Ok(status) if status.success() => Ok(()),
            other => Err(VerifyError::new(format!("cp: {other:?}"))),
        }
    }
}

/// What is in the directory `root`; of the built bundles, one layout each.
fn entries(root: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(root).unwrap();
    entries.map(|e| e.unwrap().path()).collect()
}

/// Stands in for the signature of a bundle built from this checkout: only `images.yml` on main
/// can sign one. That `run()` insists on the real identity is shown by
/// [`a_bundle_that_only_lacks_our_signature_is_refused_by_the_real_signature_check`].
#[derive(Debug)]
struct BuiltHere;

impl ImageVerifier for BuiltHere {
    fn verify(&self, _: &ImageRef, _: &SignatureIdentity) -> Result<(), VerifyError> {
        Ok(())
    }
}

/// Every bundle of `images/toolchains/`, built from this checkout, and a supply that pins exactly
/// these. They are sorted by name.
fn local_bundles() -> (Vec<Toolchain>, ToolchainSupply) {
    let root = PathBuf::from(std::env::var_os(BUNDLES).unwrap_or_else(|| {
        panic!("{BUNDLES} is not set: build the bundles with images/toolchains/build.sh first")
    }));
    let mut toolchains = Vec::new();
    let mut pins = serde_json::Map::new();
    for layout in entries(&root) {
        let toolchain = Toolchain::parse(layout.file_name().unwrap().to_str().unwrap()).unwrap();
        let index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(layout.join("index.json")).unwrap()).unwrap();
        let digest = index["manifests"][0]["digest"].as_str().unwrap();
        let name = toolchain.name();
        let bundle = format!("ghcr.io/pmkdev/microbox-toolchain-{name}@{digest}");
        pins.entry(name)
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .unwrap()
            .insert(toolchain.version().to_owned(), bundle.into());
        toolchains.push(toolchain);
    }
    toolchains.sort();
    let pins = serde_json::json!({ "toolchains": pins }).to_string();
    let supply = ToolchainSupply {
        pinned: PinnedToolchains::from_json(&pins).unwrap(),
        verifier: Arc::new(BuiltHere),
        fetcher: Arc::new(LocalBundles(root)),
    };
    (toolchains, supply)
}

/// The Python bundle built from this checkout, and a supply that has it.
fn local_python() -> (Toolchain, ToolchainSupply) {
    let (toolchains, supply) = local_bundles();
    let python = toolchains.into_iter().find(|t| t.name() == "python");
    (python.expect("no python bundle was built"), supply)
}

/// The lines the agent added to `file`, from the run's patch.
fn added_lines(outcome: &RunOutcome, file: &str) -> Vec<String> {
    assert_eq!(outcome.status, RunStatus::Succeeded, "{:?}", outcome.status);
    let patch = std::fs::read_to_string(outcome.patch_file.as_ref().unwrap()).unwrap();
    patch
        .split("diff --git ")
        .find(|part| part.starts_with(&format!("a/{file} ")))
        .unwrap_or_else(|| panic!("{file} is not in the patch: {patch}"))
        .lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
        .map(|l| l[1..].to_owned())
        .collect()
}

#[test]
fn a_box_has_the_python_bundle_only_when_the_run_asks_for_it_and_no_mount_more() {
    // INV-04, INV-30. The same task in a box without and with the bundle, both offline.
    let task = "awk '{print $1, $2, $3}' /proc/mounts > mounts.txt
        command -v python3 > which.txt || echo none > which.txt";
    let without_dir = Dir::new("no-toolchain");
    let without = run_l2(request(&without_dir, task, &[]));
    assert_eq!(added_lines(&without, "which.txt"), ["none"]);

    let (python, supply) = local_python();
    let dir = Dir::new("toolchain");
    let mut with = request(&dir, task, &[]);
    with.toolchains = supply;
    with.policy.toolchains = vec![python.clone()];
    let with = run_l2(with);
    let home = format!("/opt/microbox/toolchains/python/{}", python.version());
    assert_eq!(
        added_lines(&with, "which.txt"),
        [format!("{home}/bin/python3")]
    );
    assert_eq!(
        added_lines(&with, "mounts.txt"),
        added_lines(&without, "mounts.txt"),
        "the toolchain added a mount"
    );
    let events = events(&with);
    let copied = events
        .iter()
        .find(|e| e["type"] == "toolchain_copied")
        .unwrap();
    println!(
        "copy time of {python}: {} ms for {} bytes",
        copied["duration_ms"], copied["bytes"]
    );
}

#[test]
fn the_agent_uses_python_offline_and_cannot_change_it() {
    let (python, supply) = local_python();
    let home = format!("/opt/microbox/toolchains/python/{}", python.version());
    let dir = Dir::new("toolchain-use");
    // Each failure has its own exit code. The package is one the task makes itself: nothing is
    // downloaded.
    let task = format!(
        r#"[ "$(id -un)" = agent ] || exit 11
        [ "$(python3 -c 'import platform; print(platform.python_version())')" = {version} ] || exit 12
        python3 -c 'import bz2, ctypes, lzma, readline, sqlite3, ssl, uuid, zlib' || exit 13
        [ "$(bash -lc 'command -v python3')" = {home}/bin/python3 ] || exit 14
        mkdir -p /tmp/pkg/greet && echo 'WORD = "hi"' > /tmp/pkg/greet/__init__.py
        python3 -m venv /tmp/venv || exit 15
        /tmp/venv/bin/pip --version || exit 16
        echo 'import greet, unittest
class T(unittest.TestCase):
    def test_word(self): self.assertEqual(greet.WORD, "hi")' > /tmp/pkg/test_greet.py
        (cd /tmp/pkg && /tmp/venv/bin/python -m unittest -q) || exit 17
        [ -z "$(find /opt/microbox /etc/profile.d ! -user root)" ] || exit 21
        [ -z "$(find /opt/microbox /etc/profile.d -writable ! -type l)" ] || exit 22
        touch {home}/x && exit 23
        echo x >> {home}/bin/python3 && exit 24
        rm -f {home}/bin/python3 && exit 25
        mv {home} /tmp/moved && exit 26
        chmod -R u+w {home}/bin && exit 27
        echo x >> /etc/profile.d/microbox-toolchains.sh && exit 28
        [ -z "$(find {home} -perm /6000)" ] || exit 29
        exit 0"#,
        version = python.version()
    );
    let mut request = request(&dir, &task, &[]);
    request.toolchains = supply;
    request.policy.toolchains = vec![python];
    let outcome = run_l2(request);
    assert_eq!(outcome.status, RunStatus::Succeeded, "{:?}", outcome.status);
}

/// The project in the directory `project` of this repository builds and passes its tests in a box
/// that has `toolchains`, and nothing in it asked for the network.
fn builds_offline_in_a_box(project: &str, toolchains: Vec<Toolchain>, supply: ToolchainSupply) {
    let dir = Dir::new("project");
    let repo = dir.0.join("repo");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(project);
    let copied = Command::new("cp").arg("-R").args([&source, &repo]).status();
    assert!(copied.unwrap().success(), "cannot copy {project}");
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let task = "./test.sh > /tmp/output 2>&1 || { cp /tmp/output output.txt; }
        echo done >> output.txt
        du -sm /opt/microbox/toolchains/*/* > disk.txt";
    let mut request = request_in(&dir.0, &repo, task, &[]);
    request.toolchains = supply;
    request.policy.toolchains = toolchains.clone();

    let outcome = run_l2(request);

    assert_eq!(added_lines(&outcome, "output.txt"), ["done"], "{project}");
    let events = events(&outcome);
    let denials: Vec<_> = events.iter().filter(|e| e["type"] == "denial").collect();
    assert!(
        denials.is_empty(),
        "{project} used the network: {denials:?}"
    );
    for toolchain in &toolchains {
        let copied = events
            .iter()
            .find(|e| e["type"] == "toolchain_copied" && e["toolchain"] == toolchain.to_string())
            .unwrap();
        println!(
            "copy time of {toolchain}: {} ms for {} bytes",
            copied["duration_ms"], copied["bytes"]
        );
    }
    for line in added_lines(&outcome, "disk.txt") {
        println!("MiB on the box's disk: {line}");
    }
}

/// The Playwright that the Chromium bundle is built for, and the SHA-256 of each npm archive of
/// it. The versions are those of `images/toolchains/chromium-161/Dockerfile`.
const PLAYWRIGHT: &str = "1.66.1";
const PLAYWRIGHT_PACKAGES: [(&str, &str, &str); 3] = [
    (
        "playwright-core",
        "playwright-core",
        "278b23535e0c0047aba3e773dc6733320afcc029d045664ee56b6e0d272ec743",
    ),
    (
        "playwright",
        "playwright",
        "572dae9215ae554dcb8356ca57ca636766ca7968bf0acee666156c06dc2af1c2",
    ),
    (
        "@playwright/test",
        "test",
        "73f5df3a085b9d23ec84a2aa659b7c103fbb0eb63c1f9d5bc994a3e27f48f726",
    ),
];

/// Downloads one npm archive, compares it and unpacks it into `$1`, as `npm ci` would.
const FETCH_PACKAGE: &str = r#"
mkdir -p "$1"
curl --fail --silent --show-error --location --retry 3 --output "$1/archive.tgz" "$2"
echo "$3  $1/archive.tgz" | sha256sum --check --strict
tar -xzf "$1/archive.tgz" -C "$1" --strip-components=1 --no-same-owner
rm "$1/archive.tgz"
"#;

#[test]
fn a_playwright_test_drives_the_chromium_bundle_against_a_page_in_the_box() {
    let (built, supply) = local_bundles();
    let toolchains: Vec<_> = built
        .into_iter()
        .filter(|t| t.name() == "chromium" || t.name() == "node")
        .collect();
    assert_eq!(toolchains.len(), 2, "{toolchains:?}");
    let dir = Dir::new("playwright");
    let repo = dir.0.join("repo");
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/playwright");
    let copied = Command::new("cp")
        .arg("-R")
        .args([&project, &repo])
        .status();
    assert!(copied.unwrap().success());
    for (package, archive, sha256) in PLAYWRIGHT_PACKAGES {
        let url = format!("https://registry.npmjs.org/{package}/-/{archive}-{PLAYWRIGHT}.tgz");
        let fetched = Command::new("sh")
            .args(["-euc", FETCH_PACKAGE, "sh"])
            .arg(repo.join("node_modules").join(package))
            .args([&url, sha256])
            .status();
        assert!(fetched.unwrap().success(), "cannot fetch {package}");
    }
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A", "-f"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let task = "./test.sh > /tmp/output 2>&1; echo $? > status.txt
        tail -c 4000 /tmp/output > output.txt";
    let mut request = request_in(&dir.0, &repo, task, &[]);
    request.toolchains = supply;
    request.policy.toolchains = toolchains;

    let outcome = run_l2(request);

    let output = added_lines(&outcome, "output.txt").join("\n");
    assert_eq!(added_lines(&outcome, "status.txt"), ["0"], "{output}");
    assert!(output.contains("1 passed"), "{output}");
    let denials: Vec<_> = events(&outcome)
        .into_iter()
        .filter(|e| e["type"] == "denial")
        .collect();
    assert!(denials.is_empty(), "the test used the network: {denials:?}");
}

/// The bundles of `images/toolchains/`: each directory with what its Dockerfile calls it.
fn bundle_directories() -> Vec<(Toolchain, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../images/toolchains");
    let mut bundles: Vec<_> = entries(&root)
        .into_iter()
        .filter(|path| path.is_dir())
        .map(|path| {
            let dockerfile = std::fs::read_to_string(path.join("Dockerfile")).unwrap();
            let arg = |name: &str| {
                let mut lines = dockerfile.lines();
                lines.find_map(|l| l.strip_prefix(name)).unwrap().to_owned()
            };
            let toolchain = Toolchain::new(&arg("ARG NAME="), &arg("ARG VERSION=")).unwrap();
            let directory = path.file_name().unwrap().to_str().unwrap();
            (toolchain, format!("images/toolchains/{directory}/project"))
        })
        .collect();
    bundles.sort();
    bundles
}

#[test]
fn a_small_project_per_toolchain_builds_and_tests_offline_in_a_box() {
    let (built, supply) = local_bundles();
    let bundles = bundle_directories();
    let expected: Vec<_> = bundles.iter().map(|(toolchain, _)| toolchain).collect();
    assert!(!expected.is_empty());
    assert_eq!(built.iter().collect::<Vec<_>>(), expected);
    for (toolchain, project) in &bundles {
        builds_offline_in_a_box(project, vec![toolchain.clone()], supply.clone());
    }
}

#[test]
fn one_box_with_every_toolchain_builds_and_tests_a_project_that_needs_them_all() {
    let (mut toolchains, supply) = local_bundles();
    // A box takes a toolchain in one version only.
    toolchains.dedup_by(|a, b| a.name() == b.name());
    builds_offline_in_a_box(
        "crates/microbox-microsandbox/tests/fixtures/three-toolchains",
        toolchains,
        supply,
    );
}

#[test]
fn a_bundle_that_only_lacks_our_signature_is_refused_by_the_real_signature_check() {
    // INV-04. The same bundle, digest and fetch as in the tests above, which run it; only the
    // signature check is the real one, and nobody signed this build. Without that check the run
    // would succeed.
    let (python, supply) = local_python();
    let dir = Dir::new("toolchain-unsigned");
    let mut request = request(&dir, "true", &[]);
    request.toolchains = ToolchainSupply {
        verifier: Arc::new(CosignVerifier::new()),
        ..supply
    };
    request.policy.toolchains = vec![python];

    let outcome = run_l2(request);

    assert!(
        matches!(
            outcome.status,
            RunStatus::ToolchainRejected(ToolchainRejection::SignatureInvalid { .. })
        ),
        "{:?}",
        outcome.status
    );
    assert_eq!(outcome.exit_code().code(), 11);
    let events = events(&outcome);
    assert!(events.iter().any(|e| e["type"] == "toolchain_rejected"));
    let boxes = std::fs::read_dir(dir.0.join("state").join("boxes"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(boxes, 0, "a box was recorded for a refused bundle");
}

#[test]
fn cosign_fetches_a_published_image_by_its_digest() {
    // The fetch every bundle takes, against the registry, with the published microbox-base, an
    // image of several layers: the blob under the pinned digest is the manifest, and every
    // layer it names is there under its own digest.
    let image = pinned().get(IMAGE).unwrap().clone();
    let dir = Dir::new("fetch");
    let layout = dir.0.join("layout");
    CosignFetcher::new().fetch(&image, &layout).unwrap();
    let blob = |digest: &str| {
        let path = layout.join("blobs").join(digest.replace(':', "/"));
        let sum = Command::new("sha256sum").arg(&path).output().unwrap();
        let sum = String::from_utf8(sum.stdout).unwrap();
        assert_eq!(
            format!("sha256:{}", sum.split_whitespace().next().unwrap()),
            digest
        );
        path
    };
    let manifest = std::fs::read(blob(image.digest())).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    let layers = manifest["layers"].as_array().unwrap();
    assert!(!layers.is_empty());
    for layer in layers {
        assert!(layer["mediaType"].as_str().unwrap().ends_with("gzip"));
        blob(layer["digest"].as_str().unwrap());
    }
}
