//! L1: no process the CLI starts inherits a secret from the CLI's environment (INV-22, ADR-0006).
//!
//! The test process cannot put a secret into its own environment without `unsafe`, so the test
//! re-runs itself as a child process ("probe") with `CLAUDE_CODE_OAUTH_TOKEN=dummy-secret-0000`
//! in its environment and a fake `git` first on `PATH`. The probe performs a full run against the
//! fake runtime: git reads the project policy and builds the workspace, a `pre-start` and an
//! `on-violation` hook run, `stty` hides the KeePassXC password prompt, `keepassxc-cli` reads an
//! entry, `cosign` verifies the image, `curl` downloads the agent bundle. Every one of these children dumps its environment; the outer test asserts that none of the dumps holds the value.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use microbox::{
    AgentBundle, AgentCommand, BaseCommit, CosignVerifier, CurlFetcher, ExitCode, HostEnv,
    ImageChoice, ImageRequest, Keepassxc, KeepassxcUnlock, Limits, PolicyRequest, RunRequest,
    SecretProviders, SecretViolation, WorkspaceRequest, run,
};
use support::{
    AGENT_ARCHIVE, FakeRuntime, Script, TEST_AGENT, TempDir, base_commit_with_policy, kvm_present,
    pinned_images, script,
};

const DUMMY: &str = "dummy-secret-0000";
const TEST_NAME: &str = "no_child_process_inherits_a_secret_from_the_cli_environment";
/// Set in the probe: the directory prepared by the outer test.
const PROBE_DIR: &str = "MICROBOX_TEST_CHILD_ENV_PROBE";

#[test]
fn no_child_process_inherits_a_secret_from_the_cli_environment() {
    if let Some(dir) = std::env::var_os(PROBE_DIR) {
        probe(Path::new(&dir));
        return;
    }

    let dir = TempDir::new("child-env");
    let dumps = dir.path().join("dumps");
    std::fs::create_dir_all(&dumps).unwrap();
    let dump = |name: &str| format!("env >> '{}'", dumps.join(name).display());

    // The fixture repository is built here, before the fake git is on PATH.
    let pre_start = script(&dir, "pre-start.sh", &dump("pre-start.env"));
    let on_violation = script(&dir, "on-violation.sh", &dump("on-violation.env"));
    let policy = format!(
        r#"profiles = ["llm-anthropic"]

[secrets.EXTRA_TOKEN]
source = "keepassxc:Dev/Extra"
hosts = ["api.anthropic.com"]
headers = ["X-Api-Key"]
reason = "second credential"

[hooks]
pre_start = [{{ command = ["{}"] }}]
on_violation = [{{ command = ["{}"] }}]
"#,
        pre_start.display(),
        on_violation.display()
    );
    let base = base_commit_with_policy(&dir, &policy);
    std::fs::write(dir.path().join("repo-path"), base.repo.to_str().unwrap()).unwrap();

    let real_git = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_executable(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\n{}\nexec '{}' \"$@\"\n",
            dump("git.env"),
            real_git.trim()
        ),
    );
    write_executable(
        &dir.path().join("keepassxc-cli"),
        &format!(
            "#!/bin/sh\n{}\nread -r password\nwhile read -r line; do\n  case \"$line\" in\n    quit) exit 0 ;;\n    *) echo dummy-secret-1111 ;;\n  esac\ndone\n",
            dump("keepassxc.env")
        ),
    );
    // `keepassxc-cli` with the `Prompt` unlock hides the password input with `stty`, looked up
    // on PATH like any other program.
    write_executable(
        &bin.join("stty"),
        &format!("#!/bin/sh\n{}\n", dump("stty.env")),
    );
    let cosign_report =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/cosign/verify-ok.stdout");
    write_executable(
        &dir.path().join("cosign"),
        &format!(
            "#!/bin/sh\n{}\ncat '{}'\n",
            dump("cosign.env"),
            cosign_report.display()
        ),
    );
    write_executable(
        &dir.path().join("curl"),
        &format!(
            "#!/bin/sh\n{}\nprintf '{}'\n",
            dump("curl.env"),
            std::str::from_utf8(AGENT_ARCHIVE).unwrap()
        ),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
        .env(PROBE_DIR, dir.path())
        .env("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(out.status.success(), "probe failed: {out:?}");

    for name in [
        "git.env",
        "pre-start.env",
        "on-violation.env",
        "keepassxc.env",
        "cosign.env",
        "curl.env",
        "stty.env",
    ] {
        let text = std::fs::read_to_string(dumps.join(name))
            .unwrap_or_else(|e| panic!("{name} was not written: {e}"));
        assert!(!text.is_empty(), "{name} is empty");
        assert!(!text.contains(DUMMY), "{name} holds the secret:\n{text}");
        assert!(
            !text.contains("CLAUDE_CODE_OAUTH_TOKEN"),
            "{name} holds the variable:\n{text}"
        );
        assert!(
            !text.contains("CARGO_"),
            "{name} inherited the environment:\n{text}"
        );
    }
}

/// The run inside the child process, whose environment holds the dummy secret.
fn probe(dir: &Path) {
    assert_eq!(
        std::env::var("CLAUDE_CODE_OAUTH_TOKEN").as_deref(),
        Ok(DUMMY)
    );
    let repo = PathBuf::from(std::fs::read_to_string(dir.join("repo-path")).unwrap());
    let runtime = FakeRuntime::new(Script {
        secret_violations: vec![SecretViolation {
            secret: "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
            destination: "evil.example.com".to_owned(),
            observed_at: "2026-12-01T22:06:13.037122Z".to_owned(),
        }],
        ..Script::default()
    });
    let kvm_dir = TempDir::new("child-env-probe");
    let base = BaseCommit {
        repo,
        rev: "HEAD".to_owned(),
    };
    let request = RunRequest {
        task: AgentCommand::new("echo hello"),
        policy: PolicyRequest {
            base: Some(base.clone()),
            ..PolicyRequest::default()
        },
        events_dir: dir.join("events"),
        kvm: kvm_present(&kvm_dir),
        secrets: SecretProviders {
            env: HostEnv::from_process(),
            keepassxc: Some(Keepassxc {
                program: dir.join("keepassxc-cli"),
                database: dir.join("db.kdbx"),
                // Prompt: the password is read from stdin (empty here) with echo turned off by
                // `stty`, which must not inherit the secret either.
                unlock: KeepassxcUnlock::Prompt,
            }),
            ..SecretProviders::default()
        },
        hook_timeout: std::time::Duration::from_secs(5),
        state_dir: dir.join("state"),
        limits: Limits::default(),
        workspace: WorkspaceRequest {
            base,
            worktrees_dir: dir.join("worktrees"),
        },
        image: ImageRequest {
            choice: ImageChoice::Pinned("microbox-claude".to_owned()),
            pinned: pinned_images(),
            verifier: Arc::new(CosignVerifier::with_program(dir.join("cosign"))),
            store: None,
            ci: false,
        },
        toolchains: support::no_toolchains(),
        packages: None,
        agent: Some(AgentBundle {
            recipe: TEST_AGENT,
            fetcher: Arc::new(CurlFetcher::with_program(dir.join("curl"))),
        }),
    };

    let outcome = run(request, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
}

fn write_executable(path: &Path, text: &str) {
    support::write_executable(path, text);
}
