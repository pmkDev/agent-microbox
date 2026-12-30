//! L1: agent bundles (INV-06, ADR-0017), observed through the main seam with a fake download, and
//! the production download with a fake `curl`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use microbox::{
    AgentFetcher, AgentRecipe, CLAUDE_CODE, CurlFetcher, ExitCode, HostEnv, RecipeFields,
    RunOutcome, RunRequest, RunStatus, run,
};
use support::{
    AGENT_ARCHIVE, Call, FakeDownload, FakeRuntime, FakeVerifier, PYTHON, Script, SetupHang,
    TEST_AGENT, TempDir, base_commit_with_policy, kvm_present, list_tree, python_bundle,
    read_events, request, script, test_agent, toolchain, toolchain_supply,
};

/// The test agent as an event names it.
const AGENT: &str = "test-agent@1.2.3";

/// A request for [`TEST_AGENT`] on a host that can run boxes. Every request in `dir` has the same
/// state directory.
fn agent_request(dir: &TempDir, download: &Arc<FakeDownload>) -> RunRequest {
    let mut req = request(dir, kvm_present(dir));
    req.agent = Some(test_agent(download.clone()));
    req
}

/// Where the archive stays between runs.
fn kept(dir: &TempDir) -> PathBuf {
    dir.path().join("state/agents/test-agent-1.2.3.tgz")
}

fn calls(runtime: &FakeRuntime) -> Vec<String> {
    runtime.calls().iter().map(Call::short).collect()
}

/// The archives of agent bundles that reached a box.
fn copied(runtime: &FakeRuntime) -> Vec<Vec<u8>> {
    let archives = runtime.calls().into_iter().filter_map(|call| match call {
        Call::CopyInAgent(agent, bytes) => {
            assert_eq!(agent, AGENT);
            Some(bytes)
        }
        _ => None,
    });
    archives.collect()
}

fn event_types(events: &[serde_json::Value]) -> Vec<&str> {
    events.iter().map(|e| e["type"].as_str().unwrap()).collect()
}

/// Runs `req` and expects the bundle to be refused before a box starts; returns the reason, the
/// same in the outcome and in the `agent_bundle_rejected` event.
fn refused(req: RunRequest) -> String {
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(req, &runtime);
    assert_eq!(outcome.exit_code(), ExitCode::AgentBundleRejected);
    assert!(!runtime.started(), "a box was started");
    let events = read_events(outcome.events_file.as_ref().unwrap());
    assert_eq!(
        event_types(&events),
        [
            "run_started",
            "image_verified",
            "agent_bundle_rejected",
            "run_finished"
        ]
    );
    assert_eq!(events[2]["agent"], AGENT);
    let error = outcome.status.error().unwrap();
    assert_eq!(events[2]["reason"], error);
    assert!(error.contains(AGENT), "{error}");
    error
}

fn succeeds(req: RunRequest) -> (FakeRuntime, RunOutcome) {
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(req, &runtime);
    assert_eq!(outcome.status, RunStatus::Succeeded);
    (runtime, outcome)
}

#[test]
fn the_archive_is_downloaded_once_and_every_run_copies_it_into_its_box() {
    let dir = TempDir::new("agent-ok");
    let download = FakeDownload::of(AGENT_ARCHIVE);

    for _ in 0..2 {
        let (runtime, outcome) = succeeds(agent_request(&dir, &download));

        assert_eq!(
            calls(&runtime)[..5],
            [
                "start",
                "login_state",
                "copy_in test-agent@1.2.3",
                "copy_in",
                "exec"
            ]
        );
        assert_eq!(copied(&runtime), [AGENT_ARCHIVE]);

        // The events name the bundle, its version, its address and its checksum.
        let events = read_events(&outcome.events_file.unwrap());
        assert_eq!(
            event_types(&events),
            [
                "run_started",
                "image_verified",
                "agent_bundle_verified",
                "workspace_created",
                "agent_bundle_copied",
                "run_finished"
            ]
        );
        assert_eq!(events[2]["agent"], AGENT);
        assert_eq!(
            events[2]["url"],
            "https://agents.example.org/test-agent-1.2.3.tgz"
        );
        assert_eq!(events[2]["sha256"], TEST_AGENT.sha256);
        assert_eq!(events[4]["agent"], AGENT);
        assert_eq!(events[4]["bytes"], AGENT_ARCHIVE.len());
        assert!(events[4]["duration_ms"].is_u64());

        // Nothing but the archive stays on the host.
        assert_eq!(
            list_tree(&dir.path().join("state/agents")),
            ["test-agent-1.2.3.tgz"]
        );
    }
    assert_eq!(
        download.urls(),
        ["https://agents.example.org/test-agent-1.2.3.tgz"]
    );
}

#[test]
fn a_run_without_an_agent_bundle_downloads_and_copies_none() {
    let dir = TempDir::new("agent-none");
    let (runtime, _) = succeeds(request(&dir, kvm_present(&dir)));
    assert_eq!(calls(&runtime)[..3], ["start", "login_state", "copy_in"]);
    assert!(!dir.path().join("state/agents").exists());
}

#[test]
fn a_kept_archive_that_was_changed_is_refused_until_it_is_deleted() {
    let dir = TempDir::new("agent-changed");
    let download = FakeDownload::of(AGENT_ARCHIVE);
    succeeds(agent_request(&dir, &download));

    let same_size = [b"The", &AGENT_ARCHIVE[3..]].concat();
    let longer = [AGENT_ARCHIVE, b"+"].concat();
    for (changed, expected) in [
        (&same_size[..], TEST_AGENT.sha256),
        (&longer[..], "more than the pinned 29 bytes"),
        (&AGENT_ARCHIVE[..28], "fewer than the pinned 29 bytes"),
        (b"", "fewer than the pinned 29 bytes"),
    ] {
        std::fs::write(kept(&dir), changed).unwrap();
        let reason = refused(agent_request(&dir, &download));
        assert!(reason.contains(expected), "{reason}");
        // The message says which file it is and what helps.
        assert!(reason.contains(kept(&dir).to_str().unwrap()), "{reason}");
        assert!(reason.contains("Delete it"), "{reason}");
        // The run neither repairs nor removes it.
        assert_eq!(std::fs::read(kept(&dir)).unwrap(), changed);
        assert_eq!(download.urls().len(), 1);
    }

    std::fs::remove_file(kept(&dir)).unwrap();
    let (runtime, _) = succeeds(agent_request(&dir, &download));
    assert_eq!(copied(&runtime), [AGENT_ARCHIVE]);
    assert_eq!(download.urls().len(), 2);
}

#[test]
fn a_change_after_the_check_does_not_reach_the_box() {
    // The hook runs after the check and before the box starts. It overwrites the kept file in
    // place, as somebody who still has it open could.
    let dir = TempDir::new("agent-swapped");
    let download = FakeDownload::of(AGENT_ARCHIVE);
    let overwrite = script(
        &dir,
        "overwrite.sh",
        &format!("printf evil > '{}'", kept(&dir).display()),
    );
    let policy = format!(
        "[hooks]\npre_start = [{{ command = [\"{}\"] }}]\n",
        overwrite.display()
    );
    let mut req = agent_request(&dir, &download);
    req.policy.base = Some(base_commit_with_policy(&dir, &policy));

    let (runtime, _) = succeeds(req);

    assert_eq!(std::fs::read(kept(&dir)).unwrap(), b"evil");
    assert_eq!(copied(&runtime), [AGENT_ARCHIVE]);
}

/// The SHA-256 of [`long_archive`], from `seq -f %06.0f 0 99999 | sha256sum`.
const LONG_SHA256: &str = "66c0f762a165e26e4946de304e3b4e713d58986783b4248e7b2825512ccf1aa8";

/// An archive that no reader takes in one piece: 700,000 bytes, no two lines the same.
fn long_archive() -> Vec<u8> {
    (0..100_000)
        .flat_map(|n| format!("{n:06}\n").into_bytes())
        .collect()
}

/// A run with [`long_archive`] whose project policy has a `pre-start` hook, so between the check
/// and the box. The hook runs `change` with `$copy`, the run's own copy: that has no name, but
/// every process of the same user can open it below `/proc`.
fn run_with_changed_copy(dir: &TempDir, change: &str) -> (FakeRuntime, RunOutcome) {
    let hook = script(
        dir,
        "change.sh",
        &format!(
            "copy=
             for fd in /proc/$PPID/fd/*; do
               case \"$(readlink \"$fd\")\" in '{}/state/agent-'*) copy=$fd ;; esac
             done
             [ -n \"$copy\" ] || exit 1
             {change}",
            dir.path().display()
        ),
    );
    let policy = format!(
        "[hooks]\npre_start = [{{ command = [\"{}\"] }}]\n",
        hook.display()
    );
    let mut req = agent_request(dir, &FakeDownload::of(&long_archive()));
    req.agent.as_mut().unwrap().recipe = AgentRecipe::for_tests(RecipeFields {
        sha256: LONG_SHA256,
        size: 700_000,
        ..*TEST_AGENT
    });
    req.policy.base = Some(base_commit_with_policy(dir, &policy));
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(req, &runtime);
    (runtime, outcome)
}

#[test]
fn a_change_to_the_runs_own_copy_ends_the_run_before_the_changed_bytes_reach_the_box() {
    for change in [
        "printf evil 1<>\"$copy\"",
        "printf evil | dd of=\"$copy\" bs=1 seek=690000 conv=notrunc 2>/dev/null",
        "printf evil > \"$copy\"",
        ": > \"$copy\"",
    ] {
        let dir = TempDir::new("agent-copy-changed");
        let (runtime, outcome) = run_with_changed_copy(&dir, change);

        assert_eq!(
            outcome.exit_code(),
            ExitCode::AgentBundleRejected,
            "{change}"
        );
        // The box got the start of the right archive at most, and the agent never ran.
        let copied = copied(&runtime);
        assert_eq!(copied.len(), 1);
        assert!(copied[0].len() < 700_000, "{change}");
        assert!(long_archive().starts_with(&copied[0]), "{change}");
        assert!(!calls(&runtime).contains(&"exec".to_owned()), "{change}");
        assert!(runtime.destroyed());

        let events = read_events(&outcome.events_file.unwrap());
        assert_eq!(
            event_types(&events),
            [
                "run_started",
                "image_verified",
                "agent_bundle_verified",
                "workspace_created",
                "hook_result",
                "agent_bundle_rejected",
                "run_finished"
            ]
        );
        let reason = events[5]["reason"].as_str().unwrap();
        assert!(reason.contains("changed after the check"), "{reason}");
    }
}

#[test]
fn what_is_appended_to_the_runs_own_copy_does_not_reach_the_box() {
    let dir = TempDir::new("agent-copy-longer");
    let (runtime, outcome) = run_with_changed_copy(&dir, "printf evil >> \"$copy\"");
    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(copied(&runtime) == [long_archive()]);
}

#[test]
fn a_link_or_a_special_file_in_place_of_the_kept_archive_is_refused() {
    let dir = TempDir::new("agent-link");
    let download = FakeDownload::of(AGENT_ARCHIVE);
    std::fs::create_dir_all(kept(&dir).parent().unwrap()).unwrap();

    // Not even one to the right content, and a link to nothing is no reason to download.
    let elsewhere = dir.path().join("elsewhere");
    std::fs::write(&elsewhere, AGENT_ARCHIVE).unwrap();
    for target in [elsewhere, dir.path().join("nothing")] {
        std::os::unix::fs::symlink(target, kept(&dir)).unwrap();
        refused(agent_request(&dir, &download));
        std::fs::remove_file(kept(&dir)).unwrap();
    }

    // A FIFO would block whoever opens it.
    let made = std::process::Command::new("mkfifo")
        .arg(kept(&dir))
        .status();
    assert!(made.unwrap().success());
    let reason = refused(agent_request(&dir, &download));
    assert!(reason.contains("not a regular file"), "{reason}");
    assert!(download.urls().is_empty());
}

#[test]
fn a_download_that_is_not_the_pinned_archive_is_refused_and_not_kept() {
    let same_size = [b"The", &AGENT_ARCHIVE[3..]].concat();
    let longer = [AGENT_ARCHIVE, b"+"].concat();
    for (download, expected) in [
        (FakeDownload::of(&same_size), TEST_AGENT.sha256),
        (FakeDownload::of(&longer), "more than the pinned 29 bytes"),
        (FakeDownload::of(b""), "fewer than the pinned 29 bytes"),
        // Whatever arrived before the failure counts for nothing.
        (
            FakeDownload::failing(AGENT_ARCHIVE, "no route to host"),
            "no route to host",
        ),
    ] {
        let dir = TempDir::new("agent-download");
        let reason = refused(agent_request(&dir, &download));
        assert!(reason.contains(expected), "{reason}");
        assert!(reason.contains(&TEST_AGENT.url()), "{reason}");
        assert_eq!(
            list_tree(&dir.path().join("state/agents")),
            Vec::<String>::new()
        );
    }
}

#[test]
fn a_secret_value_in_the_reason_is_redacted_everywhere() {
    const DUMMY: &str = "dummy-secret-0000";
    let dir = TempDir::new("agent-redact");
    let download = FakeDownload::failing(b"", &format!("bad token {DUMMY}"));
    let mut req = agent_request(&dir, &download);
    req.policy.profiles = vec!["llm-anthropic".to_owned()];
    req.secrets.env = HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)]);

    let outcome = run(req, &FakeRuntime::new(Script::default()));

    assert_eq!(outcome.exit_code(), ExitCode::AgentBundleRejected);
    let events = std::fs::read_to_string(outcome.events_file.as_ref().unwrap()).unwrap();
    let output = format!("{events}\n{}", outcome.summary_json());
    assert!(!output.contains(DUMMY), "{output}");
    assert!(output.contains("bad token [redacted:"), "{output}");
}

#[test]
fn an_agent_bundle_combines_with_toolchains_and_goes_in_before_the_workspace() {
    let dir = TempDir::new("agent-toolchain");
    let supply = toolchain_supply(python_bundle(), Arc::new(FakeVerifier::accepting()));
    let mut req = agent_request(&dir, &FakeDownload::of(AGENT_ARCHIVE));
    req.toolchains = supply.request();
    req.policy.toolchains = vec![toolchain(PYTHON)];

    let (runtime, _) = succeeds(req);

    assert_eq!(
        calls(&runtime)[2..5],
        [
            "copy_in python@3.13.18",
            "copy_in test-agent@1.2.3",
            "copy_in"
        ]
    );
}

#[test]
fn an_image_with_login_state_gets_no_agent_bundle_either() {
    // INV-24: the image is scanned before anything is copied in.
    let dir = TempDir::new("agent-login-state");
    let runtime = FakeRuntime::new(Script {
        login_state: Ok(vec!["/root/.claude/.credentials.json".to_owned()]),
        ..Script::default()
    });
    let outcome = run(
        agent_request(&dir, &FakeDownload::of(AGENT_ARCHIVE)),
        &runtime,
    );
    assert_eq!(outcome.exit_code(), ExitCode::LoginStateFound);
    assert!(copied(&runtime).is_empty());
}

#[test]
fn copying_an_agent_bundle_is_held_to_the_setup_limit() {
    // INV-40.
    let dir = TempDir::new("agent-limit");
    let runtime = FakeRuntime::new(Script {
        setup_hang: Some(SetupHang::CopyInAgent),
        ..Script::default()
    });
    let mut req = agent_request(&dir, &FakeDownload::of(AGENT_ARCHIVE));
    req.limits.setup = Duration::from_millis(300);

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::LimitReached);
    assert!(runtime.destroyed());
    assert!(!calls(&runtime).contains(&"exec".to_owned()));
}

#[test]
fn what_a_killed_run_was_downloading_is_removed_by_the_next_run_and_the_kept_archive_stays() {
    // INV-42, also for a run without an agent bundle.
    let dir = TempDir::new("agent-leftover");
    succeeds(agent_request(&dir, &FakeDownload::of(AGENT_ARCHIVE)));
    let store = dir.path().join("state/agents");
    let (dead, live) = (
        "20261201T221500Z-3f9a0c1d2e4b5a69",
        "20261201T221500Z-3f9a0c1d2e4b5a70",
    );
    for id in [dead, live] {
        std::fs::create_dir_all(store.join(id)).unwrap();
        std::fs::write(store.join(id).join("archive"), "half of it").unwrap();
    }
    std::fs::write(store.join(format!("{dead}.lock")), "").unwrap();
    let held = microbox::OwnerLock::create(&store.join(format!("{live}.lock"))).unwrap();

    succeeds(request(&dir, kvm_present(&dir)));

    assert!(!store.join(dead).exists());
    assert!(store.join(live).join("archive").exists());
    assert_eq!(std::fs::read(kept(&dir)).unwrap(), AGENT_ARCHIVE);
    held.release().unwrap();
}

#[test]
fn a_project_policy_has_no_word_for_an_agent() {
    // INV-06: a repository can neither choose an agent nor say where one comes from.
    for policy in [
        "agent = \"test-agent\"\n",
        "[agent]\nversion = \"1.2.3\"\nreason = \"x\"\n",
        "[agents.test-agent]\nurl = \"https://example.org/a.tgz\"\nreason = \"x\"\n",
    ] {
        let dir = TempDir::new("agent-policy");
        let download = FakeDownload::of(AGENT_ARCHIVE);
        let mut req = agent_request(&dir, &download);
        req.policy.base = Some(base_commit_with_policy(&dir, policy));
        let outcome = run(req, &FakeRuntime::new(Script::default()));
        assert_eq!(outcome.exit_code(), ExitCode::PolicyRejected, "{policy}");
        let error = outcome.status.error().unwrap();
        assert!(error.contains("unknown field `agent"), "{error}");
        assert!(download.urls().is_empty());
    }
}

#[test]
fn claude_code_comes_from_anthropics_package_in_the_exact_version() {
    // The checksum itself is proven by the L2 test that downloads the archive.
    assert_eq!(
        CLAUDE_CODE.url(),
        format!(
            "https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-{}.tgz",
            CLAUDE_CODE.version
        )
    );
    assert!(microbox::profile_names().any(|name| name == CLAUDE_CODE.profile));
    // No question that nobody answers, and no update of its own.
    let settings: serde_json::Value = serde_json::from_str(CLAUDE_CODE.settings.content).unwrap();
    assert_eq!(settings["permissions"]["defaultMode"], "bypassPermissions");
    assert_eq!(settings["env"]["DISABLE_AUTOUPDATER"], "1");
    assert!(CLAUDE_CODE.env.contains(&("DISABLE_AUTOUPDATER", "1")));
}

/// Downloads `https://example.org/a.tgz`, pinned to `pinned` bytes, with a `curl` that runs
/// `body`. Returns what arrived, or why nothing did. Pin at least what `body` prints, unless it is
/// about that: whether the fetcher sees more before `body` ends is chance.
fn curl(body: &str, pinned: u64, timeout: Duration) -> Result<String, String> {
    let dir = TempDir::new("agent-curl");
    let fetcher = CurlFetcher::with_program(script(&dir, "curl", body)).with_timeout(timeout);
    let out = dir.path().join("out");
    fetcher
        .fetch(
            "https://example.org/a.tgz",
            pinned,
            std::fs::File::create_new(&out).unwrap(),
        )
        .map_err(|e| e.to_string())
        .map(|()| std::fs::read_to_string(out).unwrap())
}

const PLENTY: Duration = Duration::from_secs(60);

#[test]
fn curl_gets_fixed_arguments_and_its_output_is_the_archive() {
    assert_eq!(
        curl("printf '%s\\n' \"$@\"", 1000, PLENTY).unwrap(),
        "-q\n--silent\n--show-error\n--fail\n--proto\n=https\n--connect-timeout\n30\n\
         --max-time\n61\n--url\nhttps://example.org/a.tgz\n"
    );
}

#[test]
fn a_curl_that_fails_or_is_missing_says_why() {
    let error = curl("echo 'curl: (22) 404' >&2; exit 22", 10, PLENTY).unwrap_err();
    assert_eq!(error, "curl: (22) 404");
    let error = curl("exit 1", 10, PLENTY).unwrap_err();
    assert!(error.contains("without a reason"), "{error}");

    let dir = TempDir::new("agent-no-curl");
    let out = std::fs::File::create_new(dir.path().join("out")).unwrap();
    let missing = CurlFetcher::with_program(dir.path().join("missing"));
    let error = missing.fetch("https://example.org/", 10, out).unwrap_err();
    assert!(error.to_string().contains("curl is required"), "{error}");
}

#[test]
fn a_download_that_is_too_long_or_takes_too_long_is_stopped() {
    let started = Instant::now();
    let error = curl("echo more than ten bytes; exec sleep 60", 10, PLENTY).unwrap_err();
    assert!(error.contains("larger than the pinned 10 bytes"), "{error}");
    let error = curl("exec sleep 60", 10, Duration::from_millis(200)).unwrap_err();
    assert!(error.contains("did not finish within 0.2 s"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(30));
}
