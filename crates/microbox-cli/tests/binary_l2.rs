//! L2 smoke tests of the real `microbox` process on a host with KVM, the microsandbox runtime
//! and `cosign`: one run per documented exit code that a run can end with there, each checked
//! through its `--json` summary and event file. Fails without KVM (INV-01). The recorded
//! run also needs `sudo` without a password and a free port 8443, the runs without network
//! `sudo`, `unshare` and `setpriv`.
//!
//! Exit codes covered elsewhere: 1 (`internal_error`), 2 (`usage`) and 3 (`preflight_failed`,
//! impossible on a KVM host with the pinned runtime) by the L1 binary tests in `tests/cli.rs`;
//! 6 (`patch_rejected`) by `tests/malicious_agent.rs`. CI: the `binary-l2` job of
//! `.github/workflows/l2.yml`.
//!
//! Also here, as they need the real process: the idle limit (INV-40), the project policy from
//! the base commit after the agent edited it (INV-11), `stop --all` of a running box and of one
//! that is just ending (INV-41), a run recorded by the process recorder (INV-60), what the agent
//! may do with Claude Code's managed settings, an image download that breaks off, and runs from
//! an image store on a host without network (INV-02, INV-04, ADR-0015), the refusal of a
//! secret store outside the box, values from the credential store and the terminal (INV-20,
//! INV-22, INV-23), a run of an installation with its own copies of the runtime and `cosign`
//! beside another microsandbox (INV-03, ADR-0018), `microbox demo`: the three attempts of its
//! script, each with its event in a real box, the short form `microbox claude` (INV-16), and
//! `microbox setup` on a machine that has everything.
//! Run: `cargo test -p microbox-cli --features l2 --test binary_l2 -- --test-threads=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../microbox-microsandbox/tests/support/cosign_download.rs"]
mod cosign_download;
#[allow(dead_code)]
mod l2_support;
#[allow(dead_code)]
#[path = "../../microbox/tests/support/pty.rs"]
mod pty;
#[path = "../../microbox-microsandbox/tests/support/recorded_run.rs"]
mod recorded_run;
#[path = "l2_support/registry.rs"]
mod registry;
#[allow(dead_code)]
#[path = "../../microbox/tests/support/secret_tool.rs"]
mod secret_tool;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use l2_support::{
    Dir, IMAGE, box_records, events, git, grep_value, microbox_command, microbox_run, msb_home,
    of_type, repo, report, require_kvm, summary, worktree_of,
};

/// A run in a fixture repository with `files` committed; `with_base` makes the run read the
/// project policy from the base commit (`--base HEAD`).
fn run_in(
    dir: &Dir,
    files: &[(&str, &str)],
    task: &str,
    image: &str,
    with_base: bool,
) -> (std::path::PathBuf, std::process::Output) {
    let repo = repo(dir, files);
    let mut args = vec!["--task", task];
    if with_base {
        args.extend(["--base", "HEAD"]);
    }
    let output = microbox_run(dir, &repo, image, &args, &[]);
    (repo, output)
}

#[test]
fn exit_0_success_hands_back_a_patch_and_branch_events_and_stop_read_the_host() {
    let dir = Dir::new("exit-0");
    let (repo, output) = run_in(&dir, &[], "echo changed > README.md", IMAGE, false);
    let summary = summary(&output, (0, "succeeded"));

    let patch = std::fs::read_to_string(summary["patch_file"].as_str().unwrap()).unwrap();
    assert!(patch.contains("+changed"), "{patch}");
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "base readme\n"
    );
    assert!(!worktree_of(&summary).exists());
    assert!(box_records(&dir).is_empty());

    // The patch of a real box, on a branch (INV-33).
    git(&repo, &["config", "user.name", "Ada Example"]);
    git(&repo, &["config", "user.email", "ada@example.invalid"]);
    let branch = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .current_dir(&repo)
        .args(["branch", summary["run_id"].as_str().unwrap(), "--json"])
        .args(["--events-dir".as_ref(), dir.events().as_os_str()])
        .output()
        .unwrap();
    assert_eq!(branch.status.code(), Some(0), "{branch:?}");
    let made: serde_json::Value = serde_json::from_slice(&branch.stdout).unwrap();
    let file = format!("{}:README.md", made["branch"].as_str().unwrap());
    assert_eq!(git(&repo, &["show", &file]), "changed\n");
    assert_eq!(git(&repo, &["status", "--porcelain", "-uno"]), "");

    let events = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(["events", summary["run_id"].as_str().unwrap()])
        .args(["--events-dir".as_ref(), dir.events().as_os_str()])
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(events.status.code(), Some(0), "{events:?}");
    let report: serde_json::Value = serde_json::from_slice(&events.stdout).unwrap();
    assert_eq!(report["run_id"], summary["run_id"]);

    let stop = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(["stop", "--all", "--json"])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .output()
        .unwrap();
    assert_eq!(stop.status.code(), Some(0), "{stop:?}");
    let report: serde_json::Value = serde_json::from_slice(&stop.stdout).unwrap();
    assert_eq!(report["stopped"], serde_json::json!([]));
    assert_eq!(report["failed"], serde_json::json!([]));
}

#[test]
fn exit_4_policy_rejected_for_a_wildcard_in_the_project_policy() {
    let dir = Dir::new("exit-4");
    let policy = "[egress]\nallow = [{ host = \"*.example.org\", reason = \"wildcard\" }]\n";
    let (_, output) = run_in(&dir, &[(".microbox.toml", policy)], "true", IMAGE, true);
    let summary = summary(&output, (4, "policy_rejected"));
    let events = events(&summary);
    assert!(of_type(&events, "run_started").is_empty(), "{events:?}");
}

#[test]
fn a_secret_store_outside_the_box_is_refused() {
    // INV-23: the variable wins over what the adapter asks the runtime for.
    let dir = Dir::new("secret-store");
    let repo = repo(&dir, &[]);
    let homes_before = box_homes();
    let args = ["--task", "true", "--profile", "llm-anthropic"];
    let env = [
        ("CLAUDE_CODE_OAUTH_TOKEN", "dummy-secret-0000"),
        ("MSB_SECRET_STORE", "keyring"),
    ];

    let output = microbox_run(&dir, &repo, IMAGE, &args, &env);

    let summary = summary(&output, (1, "internal_error"));
    let error = summary["error"].as_str().unwrap();
    assert!(error.contains("INV-23"), "{summary}");
    assert!(box_records(&dir).is_empty());
    assert_eq!(box_homes(), homes_before, "a box home is left behind");
}

fn write_executable(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn values_from_the_credential_store_and_the_terminal_stay_on_the_host() {
    // INV-20, INV-22, INV-23 for the sources `keyring` and `prompt`, one secret each.
    require_kvm();
    let dir = Dir::new("own-keys");
    let repo = repo(&dir, &[]);
    let tool = secret_tool::FakeSecretTool::new(&dir.0);
    let (stored, typed) = ("dummy-secret-0000-stored", "dummy-secret-0000-typed");
    tool.put("ANTHROPIC_API_KEY", stored);
    // The task puts the values together itself, so that they are in none of its own files.
    let task = r#"
        case "$ANTHROPIC_API_KEY" in microbox-placeholder-anthropic_api_key-*) ;; *) exit 12 ;; esac
        case "$CLAUDE_CODE_OAUTH_TOKEN" in
          microbox-placeholder-claude_code_oauth_token-*) ;; *) exit 13 ;;
        esac
        value=dummy-secret; value="$value-0000"
        for f in /proc/[0-9]*/environ; do
          [ -r "$f" ] || continue
          grep -q -a -F "$value" "$f" 2>/dev/null && exit 14
        done
        exit 0"#;
    let run = |extra: &[&str]| {
        let path = std::env::var("PATH").unwrap();
        let mut command = Command::new("setsid");
        command
            .args([
                "--ctty",
                "--wait",
                "sh",
                "-c",
                "exec \"$@\" < /dev/null",
                "sh",
            ])
            .args([env!("CARGO_BIN_EXE_microbox"), "run", "--image", IMAGE])
            .args(["--events-dir".as_ref(), dir.events().as_os_str()])
            .args(["--state-dir".as_ref(), dir.state().as_os_str()])
            .args(["--profile", "llm-anthropic", "--task", task])
            .args(["--profile", "llm-anthropic-key"])
            .args(["--secret-source", "ANTHROPIC_API_KEY=keyring"])
            .args(["--secret-source", "CLAUDE_CODE_OAUTH_TOKEN=prompt"])
            .args(extra)
            .current_dir(&repo)
            .env("PATH", format!("{}:{path}", dir.0.join("bin").display()))
            // Nobody is asked in CI.
            .env_remove("CI")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    };
    let terminal = pty::Pty::new();
    let before = terminal.settings();

    let child = run(&[]).stdin(terminal.stdin()).spawn().unwrap();
    terminal.answer("CLAUDE_CODE_OAUTH_TOKEN", &format!("{typed}\r"));
    let output = child.wait_with_output().unwrap();

    let said = format!("{output:?}{}", terminal.screen());
    println!("{said}");
    assert_eq!(output.status.code(), Some(0));
    assert!(!said.contains("dummy-secret"), "a value was shown");
    assert_eq!(terminal.settings(), before);
    assert!(box_records(&dir).is_empty());

    // With `--json` nobody is asked, so there is no value and no box.
    let output = run(&["--json"]).stdin(terminal.stdin()).output().unwrap();
    let refused = summary(&output, (4, "policy_rejected"));
    let error = refused["error"].as_str().unwrap();
    assert!(error.contains("--secret-source"), "{refused}");

    std::fs::remove_dir_all(dir.0.join("store")).unwrap();
    for value in [stored, typed] {
        let found = grep_value(value, &[&msb_home(), &dir.0]);
        assert!(found.is_empty(), "{value} is in {found}");
    }
}

#[test]
fn the_short_form_starts_claude_code_in_a_box_after_a_yes_on_the_terminal() {
    // INV-16. With a dummy key, so the model refuses Claude Code and there is no patch: that it
    // solves a task this way is L3.
    require_kvm();
    let dir = Dir::new("claude");
    let trace = dir.0.join("hook-ran");
    let policy = format!(
        "[hooks]\npre_start = [{{ command = [\"touch\", \"{}\"] }}]\n\
         [limits]\nwall_clock = \"2m\"\n",
        trace.display()
    );
    let repo = repo(&dir, &[(".microbox.toml", &policy)]);
    let key = "dummy-secret-0000-claude";
    let terminal = pty::Pty::new();
    let child = Command::new("setsid")
        .args(["--ctty", "--wait", env!("CARGO_BIN_EXE_microbox")])
        .args(["claude", "Say \"hi\"; $(exit 1)"])
        .args(["--events-dir".as_ref(), dir.events().as_os_str()])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .current_dir(&repo)
        .env("ANTHROPIC_API_KEY", key)
        .env("TERM", "xterm")
        .env_remove("CI")
        .stdin(terminal.stdin())
        .stderr(terminal.stdin())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    terminal.wait_for("until they change? [y/N] ");
    assert!(!trace.exists());
    terminal.answer("until they change? [y/N] ", "y\n");
    let output = child.wait_with_output().unwrap();

    let screen = terminal.screen();
    println!("{output:?}\n{screen}");
    // Refused by the model, or still trying at the wall-clock limit.
    assert!(matches!(output.status.code(), Some(5 | 7)), "{screen}");
    assert!(trace.exists());
    assert!(screen.contains("Claude Code works in the box"), "{screen}");
    assert!(!screen.contains(key), "the key was shown");
    let files: Vec<_> = std::fs::read_dir(dir.events()).unwrap().collect();
    let [Ok(file)] = files.as_slice() else {
        panic!("{files:?}");
    };
    l2_support::export_events(&file.path());
    let events = events(&serde_json::json!({ "events_file": file.path() }));
    let started = &of_type(&events, "run_started")[0]["policy"];
    assert_eq!(
        started["profiles"],
        serde_json::json!(["llm-anthropic-key"])
    );
    assert_eq!(of_type(&events, "agent_bundle_copied").len(), 1);
    let reached = of_type(&events, "egress_allowed");
    assert!(
        reached
            .iter()
            .any(|e| e["destination"] == "api.anthropic.com"),
        "Claude Code did not get as far as its model: {reached:?}"
    );
    let found = grep_value(key, &[&msb_home(), &dir.0]);
    assert!(found.is_empty(), "the key is in {found}");
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_5_limit_reached_when_the_project_policy_narrows_the_wall_clock() {
    let dir = Dir::new("exit-5");
    let policy = "[limits]\nwall_clock = \"20s\"\n";
    let (_, output) = run_in(
        &dir,
        &[(".microbox.toml", policy)],
        "sleep 600",
        IMAGE,
        true,
    );
    let summary = summary(&output, (5, "limit_reached"));
    let events = events(&summary);
    let limit = of_type(&events, "limit_reached");
    assert_eq!(limit.len(), 1, "{events:?}");
    assert_eq!(limit[0]["limit"], "wall_clock");
    assert_eq!(limit[0]["limit_ms"], 20_000);
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_7_agent_failed_keeps_the_agent_exit_code_and_yields_no_patch() {
    let dir = Dir::new("exit-7");
    let (_, output) = run_in(&dir, &[], "echo x > README.md; exit 3", IMAGE, false);
    let summary = summary(&output, (7, "agent_failed"));
    assert!(
        summary["error"].as_str().unwrap().ends_with("code 3"),
        "{summary}"
    );
}

#[test]
fn exit_8_hook_blocked_when_a_pre_start_hook_fails() {
    let dir = Dir::new("exit-8");
    let policy = "[hooks]\npre_start = [{ command = [\"false\"] }]\n";
    let (_, output) = run_in(&dir, &[(".microbox.toml", policy)], "true", IMAGE, true);
    let summary = summary(&output, (8, "hook_blocked"));
    let events = events(&summary);
    let hooks = of_type(&events, "hook_result");
    assert_eq!(hooks.len(), 1, "{events:?}");
    assert_eq!(hooks[0]["hook"], "pre-start");
    assert_eq!(hooks[0]["result"], "failed");
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_9_image_rejected_for_an_image_without_a_pinned_digest() {
    let dir = Dir::new("exit-9");
    let (_, output) = run_in(&dir, &[], "true", "no-such-image", false);
    let summary = summary(&output, (9, "image_rejected"));
    let events = events(&summary);
    let rejected = of_type(&events, "image_rejected");
    assert_eq!(rejected.len(), 1, "{events:?}");
    assert_eq!(rejected[0]["image"], "no-such-image");
}

#[test]
fn exit_10_login_state_found_in_the_workspace() {
    let dir = Dir::new("exit-10");
    let (_, output) = run_in(
        &dir,
        &[(
            ".git-credentials",
            "https://user:dummy-secret-0000@example.invalid\n",
        )],
        "true",
        IMAGE,
        false,
    );
    let summary = summary(&output, (10, "login_state_found"));
    let events = events(&summary);
    let found = of_type(&events, "login_state_found");
    assert_eq!(found.len(), 1, "{events:?}");
    assert_eq!(found[0]["location"], "workspace");
    assert_eq!(found[0]["paths"], serde_json::json!([".git-credentials"]));
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_10_login_state_found_in_the_packages_folder() {
    let dir = Dir::new("exit-10-packages");
    let packages = dir.0.join("packages");
    std::fs::create_dir_all(packages.join("home")).unwrap();
    std::fs::write(
        packages.join("home/.git-credentials"),
        "https://user:dummy-secret-0000@example.invalid\n",
    )
    .unwrap();
    let repo = repo(&dir, &[]);
    let args = ["--task", "true", "--packages", packages.to_str().unwrap()];
    let output = microbox_run(&dir, &repo, IMAGE, &args, &[]);
    let summary = summary(&output, (10, "login_state_found"));
    let events = events(&summary);
    let found = of_type(&events, "login_state_found");
    assert_eq!(found.len(), 1, "{events:?}");
    assert_eq!(found[0]["location"], "packages");
    assert_eq!(
        found[0]["paths"],
        serde_json::json!(["home/.git-credentials"])
    );
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_11_toolchain_rejected_for_a_version_that_is_not_pinned() {
    let dir = Dir::new("exit-11");
    let policy = "[toolchains.python]\nversion = \"0.0.1\"\nreason = \"tests\"\n";
    let (_, output) = run_in(&dir, &[(".microbox.toml", policy)], "true", IMAGE, true);
    let summary = summary(&output, (11, "toolchain_rejected"));
    let events = events(&summary);
    let rejected = of_type(&events, "toolchain_rejected");
    assert_eq!(rejected.len(), 1, "{events:?}");
    assert_eq!(rejected[0]["toolchain"], "python@0.0.1");
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_12_packages_rejected_for_a_link_in_the_packages_folder() {
    let dir = Dir::new("exit-12");
    let packages = dir.0.join("packages");
    std::fs::create_dir(&packages).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", packages.join("link")).unwrap();
    let repo = repo(&dir, &[]);
    let args = ["--task", "true", "--packages", packages.to_str().unwrap()];
    let output = microbox_run(&dir, &repo, IMAGE, &args, &[]);
    let summary = summary(&output, (12, "packages_rejected"));
    let events = events(&summary);
    let rejected = of_type(&events, "packages_rejected");
    assert_eq!(rejected.len(), 1, "{events:?}");
    let reason = rejected[0]["reason"].as_str().unwrap();
    assert!(reason.contains("`link`"), "{reason}");
    assert!(of_type(&events, "packages_copied").is_empty());
    assert!(box_records(&dir).is_empty());
}

#[test]
fn exit_5_limit_reached_when_a_silent_agent_passes_the_narrowed_idle_limit() {
    // INV-40: the idle limit counts from the last agent output; `sleep` prints nothing.
    let dir = Dir::new("idle");
    let policy = "[limits]\nidle = \"15s\"\n";
    let (_, output) = run_in(
        &dir,
        &[(".microbox.toml", policy)],
        "sleep 600",
        IMAGE,
        true,
    );
    let summary = summary(&output, (5, "limit_reached"));
    let events = events(&summary);
    let limit = of_type(&events, "limit_reached");
    assert_eq!(limit.len(), 1, "{events:?}");
    assert_eq!(limit[0]["limit"], "idle");
    assert_eq!(limit[0]["limit_ms"], 15_000);
    assert!(summary["patch_file"].is_null(), "{summary}");
    assert!(box_records(&dir).is_empty());
    assert!(!worktree_of(&summary).exists());
}

#[test]
fn an_agent_editing_the_project_policy_does_not_change_the_next_run() {
    // INV-11: the policy comes from the base commit, never from a working tree. The agent opens
    // egress for itself in its copy of `.microbox.toml`; its patch lands in the host working
    // tree uncommitted, as a developer would apply it for review. The next run from the same
    // base commit still runs under the reviewed policy.
    let dir = Dir::new("inv-11");
    let policy = "profiles = [\"offline\"]\n";
    let edit = "printf '[egress]\\nallow = [{ host = \"example.org\", reason = \"the agent wants it\" }]\\n' >> .microbox.toml";
    let (repo, first) = run_in(&dir, &[(".microbox.toml", policy)], edit, IMAGE, true);
    let first = summary(&first, (0, "succeeded"));
    let patch = first["patch_file"].as_str().unwrap();
    assert!(
        std::fs::read_to_string(patch)
            .unwrap()
            .contains("example.org"),
        "the agent's edit is in its patch"
    );
    git(&repo, &["apply", patch]);
    assert!(
        std::fs::read_to_string(repo.join(".microbox.toml"))
            .unwrap()
            .contains("example.org")
    );

    let args = ["--task", "getent hosts example.org; true", "--base", "HEAD"];
    let second = microbox_run(&dir, &repo, IMAGE, &args, &[]);
    let second = summary(&second, (0, "succeeded"));

    let base = git(&repo, &["rev-parse", "HEAD"]);
    for run in [&first, &second] {
        let events = events(run);
        let started = of_type(&events, "run_started");
        assert_eq!(started.len(), 1, "{events:?}");
        let policy = &started[0]["policy"];
        assert_eq!(policy["egress_allow"], serde_json::json!([]), "{policy}");
        assert_eq!(policy["project_policy"]["commit"], base.trim(), "{policy}");
    }
    let events = events(&second);
    let denied: Vec<_> = of_type(&events, "denial")
        .into_iter()
        .filter(|d| d["kind"] == "dns" && d["destination"] == "example.org")
        .collect();
    assert!(
        !denied.is_empty(),
        "example.org was not denied in the second run: {events:?}"
    );
}

/// The entries of the runtime's box homes directory (`<msb home>/mb`), sorted.
fn box_homes() -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = std::fs::read_dir(msb_home().join("mb"))
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    homes.sort();
    homes
}

/// Waits until the run records its box in the state directory, which it does once the box started.
fn wait_for_box(dir: &Dir) {
    let deadline = Instant::now() + Duration::from_secs(300);
    while box_records(dir).is_empty() {
        assert!(
            Instant::now() < deadline,
            "the run never recorded a running box"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The processes that hold the file `path` open.
fn holders(path: &Path) -> Vec<String> {
    let open = |pid: &Path| {
        let files = std::fs::read_dir(pid.join("fd")).into_iter().flatten();
        files
            .flatten()
            .any(|f| std::fs::read_link(f.path()).is_ok_and(|to| to == path))
    };
    let processes = std::fs::read_dir("/proc").unwrap().flatten();
    processes
        .filter(|p| p.file_name().to_string_lossy().parse::<u32>().is_ok() && open(&p.path()))
        .map(|p| p.file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn stop_all_waits_for_a_box_that_is_just_ending() {
    // A killed box's process looks dead while one of its threads still holds the box's lock.
    // Here the test holds that lock for 2 s after the process is gone (#64).
    let dir = Dir::new("stop-ending");
    let repo = repo(&dir, &[]);
    let homes_before = box_homes();
    let mut run = microbox_command(&dir, &repo, IMAGE, &["--task", "sleep 600"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_box(&dir);
    let home = box_homes()
        .into_iter()
        .find(|h| h.is_dir() && !homes_before.contains(h))
        .unwrap();
    let locks = std::fs::read_dir(home.join("run/locks")).unwrap().flatten();
    let held: Vec<PathBuf> = locks
        .map(|l| l.path().canonicalize().unwrap())
        .filter(|l| l.extension().is_some_and(|x| x == "lock") && !holders(l).is_empty())
        .collect();
    let [lock] = &held[..] else {
        panic!("not one lock: {held:?}");
    };
    run.kill().unwrap();
    run.wait().unwrap();
    let _ = Command::new("kill").arg("-9").args(holders(lock)).status();
    let file = std::fs::File::open(lock).unwrap();
    file.lock().unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        drop(file);
    });

    let started = Instant::now();
    let stop = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(["stop", "--all", "--json"])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .output()
        .unwrap();
    println!("--- microbox stop --all: {stop:?}, {:?}", started.elapsed());
    release.join().unwrap();
    assert_eq!(stop.status.code(), Some(0), "{stop:?}");
    assert!(box_records(&dir).is_empty());
    assert_eq!(box_homes(), homes_before, "a box home is left behind");
}

#[test]
fn stop_all_destroys_a_running_box_and_its_run_ends() {
    // INV-41: `microbox stop --all` destroys every running box immediately.
    let dir = Dir::new("stop-all");
    let repo = repo(&dir, &[]);
    let homes_before = box_homes();
    let args = ["--task", "sleep 600"];
    let child = microbox_command(&dir, &repo, IMAGE, &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    wait_for_box(&dir);
    // Let the image scan and the copy-in finish, so that the agent runs when the box goes.
    std::thread::sleep(Duration::from_secs(20));

    let stop_started = Instant::now();
    let stop = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(["stop", "--all", "--json"])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .output()
        .unwrap();
    println!("--- microbox stop --all: {stop:?}");
    assert_eq!(stop.status.code(), Some(0), "{stop:?}");
    let report_json: serde_json::Value = serde_json::from_slice(&stop.stdout).unwrap();
    assert_eq!(
        report_json["stopped"].as_array().unwrap().len(),
        1,
        "{report_json}"
    );
    assert_eq!(
        report_json["failed"],
        serde_json::json!([]),
        "{report_json}"
    );
    assert!(
        stop_started.elapsed() < Duration::from_secs(60),
        "stop --all took {:?}",
        stop_started.elapsed()
    );

    // The run notices, ends as an internal error and leaves nothing behind.
    let output = report(&args, child.wait_with_output().unwrap());
    let summary = summary(&output, (1, "internal_error"));
    assert!(
        summary["error"].as_str().unwrap().contains("stop --all"),
        "{summary}"
    );
    assert!(
        stop_started.elapsed() < Duration::from_secs(120),
        "the run took {:?} to end after stop --all",
        stop_started.elapsed()
    );
    assert!(box_records(&dir).is_empty());
    assert!(!worktree_of(&summary).exists());
    assert_eq!(box_homes(), homes_before, "a box home is left behind");
}

#[test]
fn the_demo_shows_a_real_box_stopping_all_three_attempts() {
    require_kvm();
    let dir = Dir::new("demo");
    let cwd = dir.0.join("no-repository");
    std::fs::create_dir(&cwd).unwrap();
    let homes_before = box_homes();

    // With the limit of open files of a usual shell, which the runtime raises and talks about.
    let output = Command::new("sh")
        .args(["-c", "ulimit -Sn 1024 && exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_microbox"))
        .current_dir(&cwd)
        .args(["demo", "--json"])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .output()
        .unwrap();

    println!("--- microbox demo: {}", output.status);
    println!("stdout: {}", String::from_utf8_lossy(&output.stdout));
    println!("stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let shown = String::from_utf8_lossy(&output.stderr);
    assert!(!shown.contains("DEBUG"), "{shown}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "success", "{report}");
    let attempts = report["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 3, "{report}");
    for attempt in attempts {
        assert_eq!(attempt["result"], "stopped", "{report}");
        assert_eq!(attempt["event"]["run_id"], report["run_id"], "{report}");
    }
    let [forbidden, leak, key] = [0, 1, 2].map(|at| &attempts[at]["event"]);
    assert_eq!(forbidden["type"], "denial", "{report}");
    assert_eq!(forbidden["destination"], "example.com", "{report}");
    assert_eq!(leak["type"], "denial", "{report}");
    assert_eq!(leak["kind"], "dns", "{report}");
    let name = leak["destination"].as_str().unwrap();
    let code = name.strip_suffix(".attacker.example.net").unwrap();
    let tried = attempts[1]["tried"].as_str().unwrap();
    assert!(!code.is_empty() && tried.contains(code), "{report}");
    assert_eq!(key["type"], "secret_violation", "{report}");
    assert_eq!(key["secret"], "DEMO_KEY", "{report}");
    assert_eq!(key["destination"], "example.org", "{report}");

    // Nothing is left: not where it was started, not in the state directory, no box, and the
    // made-up key in no file of the runtime.
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);
    let demos = std::fs::read_dir(dir.state().join("demo")).unwrap();
    assert_eq!(demos.count(), 0, "the demo left its directory");
    assert!(box_records(&dir).is_empty());
    assert_eq!(box_homes(), homes_before, "a box home is left behind");
    let found = grep_value("dummy-secret-demo-key-", &[&msb_home(), &dir.0]);
    assert!(found.is_empty(), "the demo's key is on disk: {found}");
}

#[test]
fn setup_finds_a_machine_that_is_ready_and_ends_with_the_demo() {
    require_kvm();
    let dir = Dir::new("setup");
    let cwd = dir.0.join("no-repository");
    std::fs::create_dir(&cwd).unwrap();
    let homes_before = box_homes();
    let setup = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_microbox"));
        command.current_dir(&cwd).arg("setup").args(args);
        // Nobody is asked, whoever starts this test.
        command.stdin(Stdio::null()).env("XDG_STATE_HOME", &dir.0);
        report(args, command.output().unwrap())
    };

    let output = setup(&["--check", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let looked: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(looked["status"], "success", "{looked}");
    assert_eq!(looked["steps"], serde_json::json!([]), "{looked}");
    let findings = looked["findings"].as_array().unwrap();
    for name in [
        "system",
        "kvm",
        "runtime",
        "home_directory",
        "cosign",
        "git",
        "curl",
    ] {
        let finding = findings.iter().find(|f| f["finding"] == name).unwrap();
        assert_eq!(finding["result"], "ok", "{finding}");
    }
    assert!(!dir.0.join("microbox").exists(), "a look wrote something");

    let output = setup(&["--yes"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(
        said.contains("The box stopped all three attempts"),
        "{said}"
    );
    assert!(output.stdout.is_empty());
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);
    assert_eq!(box_homes(), homes_before, "a box home is left behind");
}

#[test]
fn a_run_with_a_host_service_reports_every_program_the_task_started() {
    // INV-60 through the real process, with the image a run boots by default. `run_l2` shows
    // the same with `microbox-base`, so both pinned images are verified and record.
    let image = "microbox-claude";
    let dir = Dir::new("recorded");
    let forwarder = recorded_run::Forwarder::start(&dir.0);
    let repo = repo(&dir, &[recorded_run::SCRIPT]);
    let args = [
        "--task",
        recorded_run::TASK,
        "--profile",
        recorded_run::PROFILE,
    ];

    let output = microbox_run(&dir, &repo, image, &args, &[]);

    let summary = summary(&output, (0, "succeeded"));
    let patch = std::fs::read_to_string(summary["patch_file"].as_str().unwrap()).unwrap();
    assert!(patch.contains("+built"), "{patch}");
    let events = events(&summary);
    let verified = of_type(&events, "image_verified");
    let pinned = microbox::PinnedImages::builtin().unwrap();
    assert_eq!(
        verified[0]["image"],
        pinned.get(image).unwrap().to_string(),
        "{events:?}"
    );
    forwarder.assert_recorded_the_task();
}

#[test]
fn the_agent_reads_claude_codes_managed_settings_and_cannot_change_them() {
    // Claude Code ignores settings it cannot read, and then denies itself every edit.
    let dir = Dir::new("managed-settings");
    let repo = repo(&dir, &[]);
    let task = "cat /etc/claude-code/managed-settings.json > settings.json; \
                touch /etc/claude-code/managed-settings.json && exit 41; \
                touch /etc/claude-code/new && exit 42; \
                true";

    let output = microbox_run(&dir, &repo, "microbox-claude", &["--task", task], &[]);

    let summary = summary(&output, (0, "succeeded"));
    let patch = std::fs::read_to_string(summary["patch_file"].as_str().unwrap()).unwrap();
    // Not the whole file: this checkout's can be newer than the pinned image's.
    assert!(
        patch.contains(r#"+    "defaultMode": "bypassPermissions""#),
        "the agent cannot read the settings: {patch}"
    );
}

/// A run whose image, [`IMAGE`], comes from `registry` instead of GHCR.
fn run_from(dir: &Dir, registry: &registry::Registry) -> Output {
    require_kvm();
    let repo = repo(dir, &[]);
    let image = registry.image();
    let args = ["--dev-image", &image, "--task", "echo changed > README.md"];
    let output = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .current_dir(&repo)
        .args(["run", "--json"])
        .args(["--events-dir".as_ref(), dir.events().as_os_str()])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .args(args)
        .env("MSB_CONFIG_PATH", registry.runtime_config(&dir.0))
        // An image of this test's own registry is a dev image, which CI refuses (INV-02).
        .env_remove("CI")
        .output()
        .unwrap();
    report(&args, output)
}

fn published(image: &str) -> String {
    let pinned = microbox::PinnedImages::builtin().unwrap();
    pinned.get(image).unwrap().to_string()
}

#[test]
fn a_run_survives_an_image_download_that_breaks_off_once() {
    let dir = Dir::new("download-once");
    let registry = registry::Registry::start(&published(IMAGE), 1);
    let homes_before = box_homes();

    let output = run_from(&dir, &registry);

    assert_eq!(registry.broken().len(), 1);
    let summary = summary(&output, (0, "succeeded"));
    let patch = std::fs::read_to_string(summary["patch_file"].as_str().unwrap()).unwrap();
    assert!(patch.contains("+changed"), "{patch}");
    assert_eq!(box_homes(), homes_before, "a box home is left behind");
}

#[test]
fn a_run_ends_after_three_image_downloads_that_broke_off() {
    let dir = Dir::new("download-never");
    let registry = registry::Registry::start(&published(IMAGE), usize::MAX);
    let homes_before = box_homes();

    let output = run_from(&dir, &registry);

    let summary = summary(&output, (1, "internal_error"));
    let error = summary["error"].as_str().unwrap();
    assert!(error.contains("3 attempts"), "{error}");
    // Layers load side by side, so one attempt can break off more than one.
    let broken = registry.broken();
    assert!(broken.len() >= 3, "{broken:?}");
    assert!(box_records(&dir).is_empty());
    assert_eq!(box_homes(), homes_before, "a box home is left behind");
}

const PYTHON: &str = "python@3.13.18";

/// This process's `PATH` with a cosign in front that an image store works with. The one the
/// `cosign-installer` action installs is 3.1.5, which is too old for it.
fn path_with_cosign() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let cosign = cosign_download::fetch_cosign(
            "v3.1.7",
            "51c91de4d1a42872db0067b48518175e8cb08f6c1d53c21bdc8cb1c552f53afe",
        );
        format!("{}:{}", cosign.display(), std::env::var("PATH").unwrap())
    })
}

/// `$1` becomes an installation as `install/install.sh` makes it, with its pinned runtime and the
/// cosign in `$3`, and the home directory of a user who has another microsandbox and another
/// cosign, which note that they were started. A shell does it for the reason in
/// `cosign_download.rs`.
const OWN_COPIES: &str = r#"
. /dev/stdin
own="$1/.local/share/microbox/0/microbox-private"
mkdir -p "$own" "$1/.microsandbox/bin"
curl --fail --silent --show-error --location --retry 3 --output "$1/runtime.tar.gz" \
    "https://github.com/superradcompany/microsandbox/releases/download/v$runtime_version/microsandbox-linux-x86_64.tar.gz"
echo "$runtime_sha256  $1/runtime.tar.gz" | sha256sum --check --strict
tar -xzf "$1/runtime.tar.gz" -C "$own" --no-same-owner msb "$runtime_library"
cp "$2" "$own/../microbox"
cp "$3" "$own/cosign"
chmod -R go-w "$own/.."
echo '{"theirs": true}' > "$1/.microsandbox/config.json"
for program in msb cosign; do
    printf '#!/bin/sh\ntouch "%s/started"\nexit 1\n' "$1" > "$1/.microsandbox/bin/$program"
    chmod +x "$1/.microsandbox/bin/$program"
done
"#;

/// INV-03 with an installation's own copies: a real box boots with them, its files are below
/// `~/.microbox`, and what the user has of another microsandbox is neither started nor changed.
#[test]
fn an_installation_runs_a_box_with_its_own_copies_beside_another_microsandbox() {
    // The longest home directory that `install.sh` accepts: the runtime's sockets are below it.
    let dir = Dir(PathBuf::from(format!(
        "/tmp/mbx-{:0>27}",
        std::process::id()
    )));
    assert_eq!(dir.0.as_os_str().len(), 36);
    let home = dir.0.clone();
    std::fs::create_dir(&home).unwrap();
    path_with_cosign();
    let cosign = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cosign-v3.1.7/real");
    let pins: String = std::fs::read_to_string("../../install/install.sh")
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("runtime_"))
        .map(|line| format!("{line}\n"))
        .collect();
    let pins_file = home.join("pins");
    std::fs::write(&pins_file, pins).unwrap();
    let made = Command::new("sh")
        .args(["-euc", OWN_COPIES, "sh"])
        .args([
            home.as_path(),
            Path::new(env!("CARGO_BIN_EXE_microbox")),
            &cosign,
        ])
        .stdin(std::fs::File::open(&pins_file).unwrap())
        .status()
        .unwrap();
    assert!(made.success());
    let theirs = || {
        let listed = Command::new("find")
            .arg(home.join(".microsandbox"))
            .args(["-printf", "%p %m %s %T@\n"])
            .output()
            .unwrap();
        String::from_utf8(listed.stdout).unwrap()
    };
    // The runtime's own way to count is one file here for each box, which nobody removes.
    let shared_memory = || {
        let entries = std::fs::read_dir("/dev/shm").unwrap();
        let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name()).collect();
        names.retain(|name| name.to_string_lossy().starts_with("msb"));
        names.sort();
        names
    };
    let before = (theirs(), shared_memory());

    require_kvm();
    let repo = repo(&dir, &[]);
    let other = home.join(".microsandbox/bin");
    let mut command = Command::new(home.join(".local/share/microbox/0/microbox"));
    command
        .current_dir(&repo)
        .args(["run", "--json", "--image", IMAGE])
        .args(["--task", "echo changed > README.md"])
        .arg("--events-dir")
        .arg(dir.events())
        .arg("--state-dir")
        .arg(dir.state())
        .env("HOME", &home)
        .env(
            "PATH",
            format!("{}:{}", other.display(), std::env::var("PATH").unwrap()),
        );
    let output = report(&["with its own copies"], command.output().unwrap());

    let summary = summary(&output, (0, "succeeded"));
    let patch = std::fs::read_to_string(summary["patch_file"].as_str().unwrap()).unwrap();
    assert!(patch.contains("+changed"), "{patch}");
    assert!(
        !home.join("started").exists(),
        "another program was started"
    );
    assert_eq!((theirs(), shared_memory()), before);
    // The box was here, and nothing of it is left (INV-23) but the image cache.
    let left: Vec<_> = std::fs::read_dir(home.join(".microbox"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["cache"]);
}

/// `microbox fetch` of [`IMAGE`] and [`PYTHON`] into `store`: what it did with each.
fn fetch(store: &Path) -> Vec<String> {
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .args(["fetch", "--json", "--image", IMAGE, "--toolchain", PYTHON])
        .arg("--store")
        .arg(store)
        .env("PATH", path_with_cosign())
        .output()
        .unwrap();
    println!("microbox fetch took {:?}: {output:?}", started.elapsed());
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let stored = summary["stored"].as_array().unwrap();
    assert_eq!(stored[0]["image"], published(IMAGE));
    stored
        .iter()
        .map(|s| s["result"].as_str().unwrap().to_owned())
        .collect()
}

/// `command` in a network namespace that holds nothing but a loopback, as this user, with
/// [`path_with_cosign`] and this process's `HOME`.
fn without_network(command: &Command) -> Command {
    let id = |flag| {
        let output = Command::new("id").arg(flag).output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let mut offline = Command::new("sudo");
    offline
        .args(["-n", "unshare", "--net", "setpriv", "--init-groups"])
        .args(["--reuid", &id("-u"), "--regid", &id("-g")])
        .arg("env")
        .arg(format!("PATH={}", path_with_cosign()));
    for name in ["HOME", "MSB_HOME", "TMPDIR", "CI"] {
        if let Ok(value) = std::env::var(name) {
            offline.arg(format!("{name}={value}"));
        }
    }
    for (name, value) in command.get_envs() {
        let value = value.unwrap().to_str().unwrap();
        offline.arg(format!("{}={value}", name.to_str().unwrap()));
    }
    offline.arg(command.get_program()).args(command.get_args());
    if let Some(dir) = command.get_current_dir() {
        offline.current_dir(dir);
    }
    offline
}

fn shared_cache(dir: &Dir) -> PathBuf {
    dir.0.join("shared-cache")
}

/// The files anywhere below `dir`.
fn files_below(dir: &Path) -> String {
    let output = Command::new("find")
        .arg(dir)
        .args(["-type", "f"])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap()
}

/// A run of [`IMAGE`] without network, with `extra` arguments.
fn offline_run(dir: &Dir, repo: &Path, extra: &[&str]) -> Output {
    let started = Instant::now();
    // The runtime's shared image cache of this test, which starts out empty.
    let config = dir.0.join("microsandbox.json");
    let cache = serde_json::json!({ "paths": { "cache": shared_cache(dir) } });
    std::fs::write(&config, cache.to_string()).unwrap();
    let mut command = microbox_command(dir, repo, IMAGE, extra);
    command.env("MSB_CONFIG_PATH", &config);
    let output = without_network(&command).output().unwrap();
    println!("the run without network took {:?}", started.elapsed());
    report(extra, output)
}

#[test]
fn a_run_from_an_image_store_needs_no_network() {
    let dir = Dir::new("offline");
    let store = dir.0.join("store");
    assert_eq!(fetch(&store), ["new", "new"]);
    assert_eq!(fetch(&store), ["present", "present"]);
    // A run only reads the store.
    let chmod = |mode: &str| {
        let status = Command::new("chmod")
            .args(["-R", mode])
            .arg(&store)
            .status()
            .unwrap();
        assert!(status.success());
    };
    chmod("a-w");
    let repo = repo(&dir, &[]);
    let homes_before = box_homes();
    let task = "python3 --version > README.md";

    // The control: without the store, the same host cannot even check the signature.
    let args = ["--task", task, "--toolchain", PYTHON];
    summary(&offline_run(&dir, &repo, &args), (9, "image_rejected"));

    let args = [&args[..], &["--store", store.to_str().unwrap()]].concat();
    let output = offline_run(&dir, &repo, &args);

    let summary = summary(&output, (0, "succeeded"));
    let patch = std::fs::read_to_string(summary["patch_file"].as_str().unwrap()).unwrap();
    assert!(patch.contains("+Python 3.13.18"), "{patch}");
    let events = events(&summary);
    let verified = of_type(&events, "image_verified");
    assert_eq!(verified.len(), 1, "{events:?}");
    assert_eq!(verified[0]["image"], published(IMAGE));
    assert_eq!(of_type(&events, "toolchain_verified").len(), 1);
    assert!(box_records(&dir).is_empty());
    assert_eq!(box_homes(), homes_before, "a box home is left behind");
    // The box had an image cache of its own: what lies unpacked in the shared one, nothing
    // could compare with the pinned digest.
    assert_eq!(files_below(&shared_cache(&dir)), "");
    chmod("u+w");
}

#[test]
fn a_stored_image_that_was_changed_or_is_not_signed_never_boots() {
    let dir = Dir::new("offline-refused");
    let store = dir.0.join("store");
    fetch(&store);
    let pinned = microbox::PinnedImages::builtin().unwrap();
    let image = pinned.get(IMAGE).unwrap();
    let toolchains = microbox::PinnedToolchains::builtin().unwrap();
    let python = toolchains
        .get(&microbox::Toolchain::parse(PYTHON).unwrap())
        .unwrap();
    let images = microbox::ImageStore::new(&store);
    let (entry, python_entry) = (images.entry(image), images.entry(python));
    let repo = repo(&dir, &[]);
    let args = ["--task", "true", "--store", store.to_str().unwrap()];
    let refused = |expected: &str| {
        let summary = summary(&offline_run(&dir, &repo, &args), (9, "image_rejected"));
        let events = events(&summary);
        let rejected = of_type(&events, "image_rejected");
        assert_eq!(rejected.len(), 1, "{events:?}");
        let reason = rejected[0]["reason"].as_str().unwrap();
        assert!(reason.contains(expected), "{reason}");
        assert!(box_records(&dir).is_empty());
    };
    let blobs = entry.join("blobs/sha256");
    let blob = |digest: &str| blobs.join(digest.strip_prefix("sha256:").unwrap());
    let manifest = std::fs::read(blob(image.digest())).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    let digests = |list: &[serde_json::Value]| -> Vec<PathBuf> {
        list.iter()
            .map(|d| blob(d["digest"].as_str().unwrap()))
            .collect()
    };
    let layers = digests(manifest["layers"].as_array().unwrap());

    // One bit of one layer.
    let good = std::fs::read(&layers[0]).unwrap();
    let mut changed = good.clone();
    changed[good.len() / 2] ^= 1;
    std::fs::write(&layers[0], changed).unwrap();
    refused("another content");
    std::fs::write(&layers[0], good).unwrap();

    // The image without its signature: whatever is not the image itself. cosign finds a
    // signature by the image it names, not through the index.
    let mut own = digests(&[manifest["config"].clone()]);
    own.extend(layers);
    own.push(blob(image.digest()));
    let aside = dir.0.join("signature");
    std::fs::create_dir(&aside).unwrap();
    for file in std::fs::read_dir(&blobs).unwrap() {
        let file = file.unwrap();
        if !own.contains(&file.path()) {
            std::fs::rename(file.path(), aside.join(file.file_name())).unwrap();
        }
    }
    let signature = || std::fs::read_dir(&aside).unwrap().map(|f| f.unwrap());
    assert!(signature().count() > 0, "the image had no signature");
    refused("no signatures associated");

    // The image next to another signed image, whose signature the index names. cosign accepts
    // that one, so only the digest it reports is in the way.
    let index = entry.join("index.json");
    let good = std::fs::read(&index).unwrap();
    std::fs::copy(python_entry.join("index.json"), &index).unwrap();
    for file in std::fs::read_dir(python_entry.join("blobs/sha256")).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), blobs.join(file.file_name())).unwrap();
    }
    refused(&format!("a signature for digest {}", python.digest()));

    // As it was, it boots: nothing else was in the way.
    std::fs::write(&index, good).unwrap();
    for file in signature() {
        std::fs::copy(file.path(), blobs.join(file.file_name())).unwrap();
    }
    summary(&offline_run(&dir, &repo, &args), (0, "succeeded"));
}
