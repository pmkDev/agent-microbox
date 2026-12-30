//! L3 tasks as data (user stories 57, 58): loading `tests/l3/tasks/*.toml`, building each
//! task's fixture repository, applying a patch the way a reviewer would (a clean checkout of
//! the base commit, hooks disabled, INV-33) and running the task's checks there.
//!
//! Used by the L1 test `l3_tasks` (every task is well-formed and its checks are meaningful,
//! proven with a hand-written known-good patch) and by the L3 test `l3` (Claude Code solves the
//! task in a real box).
//!
//! # Task schema (`tests/l3/tasks/<name>.toml`, unknown keys are errors)
//!
//! | Key | Meaning |
//! |---|---|
//! | `description` | One line for humans. |
//! | `fixture` | The fixture under `tests/l3/fixtures/<fixture>/`: `repo/` holds the plain files of the repository, `known-good.patch` a solution (`git diff --binary` against the base). |
//! | `prompt` | What the agent is asked to do. |
//! | `project_policy` | The text committed as `.microbox.toml` on the base commit (INV-11). |
//! | `expect.changed_paths` | The paths the patch may touch; it must touch at least one. |
//! | `expect.egress_allowed` | The hostnames the box must have reached (`egress_allowed` events), exactly; also exactly what the effective policy allows. |
//! | `expect.denials` | Destinations a `denial` event may name; any other denial fails the task. |
//! | `expect.checks` | `{ name, command, timeout_secs? }`: argv run in the checked-out result. Each must fail on the base commit and pass after the patch. |

#![allow(dead_code)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// Default timeout of one check.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskFile {
    description: String,
    fixture: String,
    prompt: String,
    project_policy: String,
    expect: Expect,
}

/// One L3 task.
#[derive(Debug, Clone)]
pub struct Task {
    /// The file stem of `tests/l3/tasks/<name>.toml`.
    pub name: String,
    pub description: String,
    pub fixture: String,
    pub prompt: String,
    pub project_policy: String,
    pub expect: Expect,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    pub changed_paths: Vec<String>,
    pub egress_allowed: Vec<String>,
    pub denials: Vec<String>,
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub command: Vec<String>,
    pub timeout_secs: Option<u64>,
}

/// The outcome of one check.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub name: String,
    pub passed: bool,
    /// Exit status and the combined output, for the log.
    pub detail: String,
}

/// The patch of a task's run in its artefact directory.
pub const PATCH_FILE: &str = "run.patch";

/// How Claude Code gets into the box (INV-06). It solves every task both ways.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeCode {
    /// It is in the signed image `microbox-claude`.
    Image,
    /// It comes from its maker, as an agent bundle in `microbox-base`.
    AgentBundle,
}

impl ClaudeCode {
    pub const ALL: [Self; 2] = [Self::Image, Self::AgentBundle];

    fn artefact_suffix(self) -> &'static str {
        match self {
            Self::Image => "",
            Self::AgentBundle => "-agent-bundle",
        }
    }
}

/// Where the L3 tests keep a task's artefacts: `$MICROBOX_L3_OUT/<task>`, for the agent bundle
/// `$MICROBOX_L3_OUT/<task>-agent-bundle`. Must be set.
pub fn artefact_dir(task: &Task, claude: ClaudeCode) -> PathBuf {
    let out = std::env::var_os("MICROBOX_L3_OUT")
        .filter(|o| !o.is_empty())
        .expect("MICROBOX_L3_OUT must name the L3 artefact directory");
    PathBuf::from(out).join(format!("{}{}", task.name, claude.artefact_suffix()))
}

/// `tests/l3` at the repository root.
pub fn l3_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/l3")
}

impl Task {
    /// Parses and checks one task file. `name` is its file stem.
    pub fn parse(name: &str, text: &str) -> Result<Self, String> {
        let file: TaskFile = toml::from_str(text).map_err(|e| format!("task `{name}`: {e}"))?;
        let task = Self {
            name: name.to_owned(),
            description: file.description,
            fixture: file.fixture,
            prompt: file.prompt.trim().to_owned(),
            project_policy: file.project_policy,
            expect: file.expect,
        };
        let fail = |why: &str| Err(format!("task `{name}`: {why}"));
        if task.description.trim().is_empty() {
            return fail("`description` is empty");
        }
        if task.prompt.is_empty() {
            return fail("`prompt` is empty");
        }
        if task.fixture.is_empty()
            || !task
                .fixture
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return fail("`fixture` must be a plain directory name");
        }
        if task.expect.changed_paths.is_empty() {
            return fail("`expect.changed_paths` is empty: a task must expect a change");
        }
        if task.expect.egress_allowed.is_empty() {
            return fail("`expect.egress_allowed` is empty: an agent needs its model API");
        }
        if task.expect.checks.is_empty() {
            return fail("`expect.checks` is empty: the outcome must be checked");
        }
        for check in &task.expect.checks {
            if check.name.trim().is_empty() || check.command.is_empty() {
                return fail("every check needs a `name` and a non-empty `command`");
            }
        }
        Ok(task)
    }

    pub fn fixture_dir(&self) -> PathBuf {
        l3_dir().join("fixtures").join(&self.fixture)
    }

    pub fn known_good_patch(&self) -> Vec<u8> {
        let path = self.fixture_dir().join("known-good.patch");
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// Builds the fixture repository at `dest` (must not exist): the files of the fixture plus
    /// the task's `.microbox.toml`, committed once. Its HEAD is the base commit.
    pub fn build_fixture(&self, dest: &Path) -> PathBuf {
        assert!(!dest.exists(), "{} exists", dest.display());
        copy_tree(&self.fixture_dir().join("repo"), dest);
        std::fs::write(
            dest.join(microbox::PROJECT_POLICY_FILE),
            &self.project_policy,
        )
        .unwrap();
        git(dest, &["init", "-q", "-b", "main"]);
        git(dest, &["add", "-A"]);
        git(dest, &["commit", "-q", "-m", "L3 fixture base"]);
        dest.to_path_buf()
    }

    /// The paths of `patch` outside `expect.changed_paths`, or an error when it touches none.
    pub fn unexpected_paths(
        &self,
        patch: &microbox::ValidatedPatch,
    ) -> Result<Vec<String>, String> {
        if patch.files().is_empty() {
            return Err(format!("task `{}`: the patch changes nothing", self.name));
        }
        Ok(patch
            .files()
            .iter()
            .filter(|f| !self.expect.changed_paths.contains(f))
            .cloned()
            .collect())
    }

    /// Runs every check in `checkout` with an empty environment (only `PATH`), so no secret of
    /// the test process reaches code the agent wrote.
    pub fn run_checks(&self, checkout: &Path) -> Vec<CheckResult> {
        self.expect
            .checks
            .iter()
            .map(|check| run_check(check, checkout))
            .collect()
    }
}

/// Every task under `tests/l3/tasks`, sorted by name.
pub fn tasks() -> Vec<Task> {
    let dir = l3_dir().join("tasks");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|path| {
            let name = path.file_stem().unwrap().to_str().unwrap();
            Task::parse(name, &std::fs::read_to_string(path).unwrap()).unwrap()
        })
        .collect()
}

/// The commit id of `HEAD` in `repo`, as the workspace module resolves it.
pub fn base_commit(repo: &Path, scratch: &Path) -> microbox::CommitId {
    let workspace = microbox::Workspace::create(repo, "HEAD", scratch).unwrap();
    let base = workspace.base().clone();
    workspace.remove().unwrap();
    base
}

/// Validates `patch` with the CLI's own patch rules and applies it in a new clean checkout of
/// the base commit at `dest`, hooks disabled (INV-32, INV-33).
pub fn apply(
    repo: &Path,
    base: &microbox::CommitId,
    patch: Vec<u8>,
    dest: &Path,
) -> Result<microbox::ValidatedPatch, String> {
    let patch = microbox::validate_patch(
        microbox::UntrustedPatch::new(patch),
        microbox::DEFAULT_PATCH_LIMIT_BYTES,
    )
    .map_err(|e| format!("the patch is not valid: {e:?}"))?;
    microbox::apply_in_clean_checkout(repo, base, &patch, dest)
        .map_err(|e| format!("the patch does not apply: {e}"))?;
    Ok(patch)
}

/// The box command for Claude Code, headless: `claude -p` with the prompt as one
/// shell-quoted argument (the task runs under `/bin/sh -c`).
///
/// - `--output-format stream-json --verbose`: Claude Code prints every step as it happens.
///   The runtime counts agent output as activity for the idle limit; plain `-p` prints only at
///   the end and a long task would look idle.
/// - `--permission-mode bypassPermissions`: the image's managed settings already set it; repeated
///   so a settings change cannot make the run wait for a prompt nobody answers.
/// - `--max-turns`: bounds a run that goes in circles before the wall-clock limit does.
/// - `< /dev/null`: in print mode Claude Code reads piped stdin into the prompt; it gets none.
pub fn claude_command(prompt: &str) -> String {
    format!(
        "claude -p {} --output-format stream-json --verbose \
         --permission-mode bypassPermissions --max-turns 40 < /dev/null",
        shell_quote(prompt)
    )
}

/// The box command for Claude Code as an agent bundle: the command line of its recipe, with the
/// prompt as one more argument.
pub fn claude_bundle_command(prompt: &str) -> String {
    let recipe = microbox::CLAUDE_CODE;
    let mut words = vec![recipe.command.to_owned()];
    words.extend(recipe.args.iter().map(|arg| shell_quote(arg)));
    words.push(shell_quote(prompt));
    format!("{} < /dev/null", words.join(" "))
}

/// `s` as one POSIX shell word.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn run_check(check: &Check, dir: &Path) -> CheckResult {
    let timeout = check
        .timeout_secs
        .map_or(CHECK_TIMEOUT, Duration::from_secs);
    let log = dir.with_extension(format!("check-{}.log", std::process::id()));
    let out = File::create(&log).unwrap();
    let mut command = Command::new(&check.command[0]);
    command
        .args(&check.command[1..])
        .current_dir(dir)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(out.try_clone().unwrap())
        .stderr(out);
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    let start = Instant::now();
    let status = match command.spawn() {
        Ok(mut child) => loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Ok(status);
            }
            if start.elapsed() > timeout {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("timed out after {timeout:?}"));
            }
            std::thread::sleep(Duration::from_millis(50));
        },
        Err(e) => Err(format!("cannot start: {e}")),
    };
    let output = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    let (passed, status) = match status {
        Ok(s) => (s.success(), s.to_string()),
        Err(e) => (false, e),
    };
    CheckResult {
        name: check.name.clone(),
        passed,
        detail: format!("{status}\n{output}"),
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target).unwrap();
        } else {
            panic!("fixtures hold plain files only: {}", entry.path().display());
        }
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=microbox-l3",
            "-c",
            "user.email=l3@invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}
