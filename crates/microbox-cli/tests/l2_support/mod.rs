//! Shared helpers of the L2 tests of the `microbox` binary (`malicious_agent`, `binary_l2`):
//! the real process, the real microsandbox runtime, a published, signed image (mostly
//! [`IMAGE`]) verified with the real cosign (INV-02 fully on, no `--dev-image`).

#[path = "../../../microbox/tests/support/quiet_git.rs"]
mod quiet_git;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use quiet_git::quiet_git;

/// The pinned image the L2 runs of the binary boot (smaller than the default
/// `microbox-claude`; the CLI path is the same). Only the recorded run and the one that reads
/// Claude Code's managed settings boot the default.
pub const IMAGE: &str = "microbox-base";

/// Fails (never skips) without a usable `/dev/kvm` (INV-01, ADR-0007).
pub fn require_kvm() {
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

/// A test directory, removed on drop.
pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "microbox-bin-l2-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn events(&self) -> PathBuf {
        self.0.join("events")
    }

    pub fn state(&self) -> PathBuf {
        self.0.join("state")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = quiet_git()
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// A fixture repository in `dir` with `files` (relative path, content) committed; its HEAD is
/// the base commit.
pub fn repo(dir: &Dir, files: &[(&str, &str)]) -> PathBuf {
    let repo = dir.0.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let base = [("README.md", "base readme\n")];
    for (path, content) in base.iter().chain(files) {
        let file = repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    repo
}

/// One `microbox run --json` of the real binary in `repo` (the current repository), with the
/// directories of `dir`, booting `image`, plus `extra` arguments and `env` variables. Prints
/// the process output and the event file for the CI log.
pub fn microbox_run(
    dir: &Dir,
    repo: &Path,
    image: &str,
    extra: &[&str],
    env: &[(&str, &str)],
) -> Output {
    let mut command = microbox_command(dir, repo, image, extra);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    report(extra, output)
}

/// The `microbox run --json` command [`microbox_run`] executes, for a test that starts it as a
/// child process and acts while it runs. Hand its output to [`report`].
pub fn microbox_command(dir: &Dir, repo: &Path, image: &str, extra: &[&str]) -> Command {
    require_kvm();
    let mut command = Command::new(env!("CARGO_BIN_EXE_microbox"));
    command
        .current_dir(repo)
        .arg("run")
        .args(["--events-dir".as_ref(), dir.events().as_os_str()])
        .args(["--state-dir".as_ref(), dir.state().as_os_str()])
        .args(["--image", image, "--json"])
        .args(extra);
    command
}

/// Prints the output of a `microbox run` with `extra` arguments and its event file for the CI
/// log, keeps the event file (see [`export_events`]) and returns the output.
pub fn report(extra: &[&str], output: Output) -> Output {
    println!("--- microbox run {extra:?}: {}", output.status);
    println!("stdout: {}", String::from_utf8_lossy(&output.stdout));
    println!("stderr: {}", String::from_utf8_lossy(&output.stderr));
    if let Ok(summary) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        && let Some(file) = summary["events_file"].as_str()
    {
        println!("{}", std::fs::read_to_string(file).unwrap_or_default());
        export_events(Path::new(file));
    }
    output
}

/// With `MICROBOX_L2_EVENTS_OUT` set (CI), keeps a copy of a run's event file there for the job
/// summary and the uploaded artefact; the test directories are removed after each test.
pub fn export_events(file: &Path) {
    let Some(out) = std::env::var_os("MICROBOX_L2_EVENTS_OUT").filter(|o| !o.is_empty()) else {
        return;
    };
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    if let Some(name) = file.file_name() {
        let _ = std::fs::copy(file, out.join(name));
    }
}

/// The `--json` summary of `output`, after checking its shape: exactly one line, exactly the
/// documented keys, the process exit code and `status` as `expected`, `error` null only on
/// success, and an event file whose `run_finished` record agrees with the summary.
pub fn summary(output: &Output, expected: (i32, &str)) -> serde_json::Value {
    let (code, status) = expected;
    assert_eq!(
        output.status.code(),
        Some(code),
        "expected exit {code} ({status}): {output:?}"
    );
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(
        stdout.lines().count(),
        1,
        "--json prints one line: {stdout}"
    );
    let summary: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let mut keys: Vec<&str> = summary
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "error",
            "events_file",
            "exit_code",
            "patch_file",
            "run_id",
            "schema_version",
            "status"
        ],
        "{summary}"
    );
    assert_eq!(summary["schema_version"], 1, "{summary}");
    assert_eq!(summary["exit_code"], code, "{summary}");
    assert_eq!(summary["status"], status, "{summary}");
    assert_eq!(
        summary["error"].is_null(),
        code == 0,
        "error is null exactly on success: {summary}"
    );
    if code != 0 {
        assert!(summary["patch_file"].is_null(), "{summary}");
    }
    let run_id = summary["run_id"].as_str().unwrap();
    let events = events(&summary);
    assert!(
        events.iter().all(|e| e["run_id"] == run_id),
        "an event of another run"
    );
    let finished = events.last().unwrap();
    assert_eq!(finished["type"], "run_finished", "{finished}");
    assert_eq!(finished["status"], status, "{finished}");
    assert_eq!(finished["exit_code"], code, "{finished}");
    summary
}

/// The records of the run's event file.
pub fn events(summary: &serde_json::Value) -> Vec<serde_json::Value> {
    let file = summary["events_file"]
        .as_str()
        .unwrap_or_else(|| panic!("no event file: {summary}"));
    std::fs::read_to_string(file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The records of `kind`.
pub fn of_type<'a>(events: &'a [serde_json::Value], kind: &str) -> Vec<&'a serde_json::Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

/// The CLI's workspace worktree of a run (`<temp>/microbox-worktrees/<run_id>`).
pub fn worktree_of(summary: &serde_json::Value) -> PathBuf {
    std::env::temp_dir()
        .join("microbox-worktrees")
        .join(summary["run_id"].as_str().unwrap())
}

/// Every box record in the state directory.
pub fn box_records(dir: &Dir) -> Vec<PathBuf> {
    std::fs::read_dir(dir.state().join("boxes"))
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "box"))
                .collect()
        })
        .unwrap_or_default()
}

pub fn msb_home() -> PathBuf {
    std::env::var_os("MSB_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".microsandbox"))
}

/// The files under `paths` that hold `value`, one per line.
pub fn grep_value(value: &str, paths: &[&Path]) -> String {
    let output = Command::new("grep")
        .args(["-r", "-l", "-a", "-F", value])
        .args(paths)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}
