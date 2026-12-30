//! What the L1 checks of the workflows share: a git repository that looks like
//! `actions/checkout`'s, to run a look at the changed files on, a directory with stand-ins for
//! programs, and just enough reading of a workflow file to check its jobs.

#[path = "../../../microbox/tests/support/quiet_git.rs"]
pub mod quiet_git;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use quiet_git::quiet_git;

pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// An empty temporary directory, removed on drop. Its path is short: a home directory in it
/// must not be too long for `install.sh`.
pub struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Scratch {
    pub fn new() -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mb-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }

    pub fn write(&self, relative: &str, content: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// Puts a stand-in for the program `name`, the shell script `script`, into `bin/`.
    pub fn program(&self, name: &str, script: &str) {
        let file = format!("bin/{name}");
        self.write(&file, script);
        fs::set_permissions(self.path(&file), fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The `PATH` on which the stand-ins of `bin/` come first.
    pub fn search_path(&self) -> String {
        format!(
            "{}:{}",
            self.path("bin").display(),
            std::env::var("PATH").unwrap()
        )
    }
}

/// A git repository in a temporary directory, removed on drop.
pub struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Repo {
    /// A repository on `main` whose first commit holds `files`.
    pub fn new(files: &[&str]) -> Repo {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("microbox-workflow-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("work")).unwrap();
        let repo = Repo(dir);
        repo.git(&["init", "--quiet", "--initial-branch=main"]);
        for file in files {
            repo.write(file, "base\n");
        }
        repo.commit("base");
        repo
    }

    pub fn work(&self) -> PathBuf {
        self.0.join("work")
    }

    pub fn git(&self, args: &[&str]) {
        self.git_in(&self.work(), args);
    }

    fn git_in(&self, dir: &Path, args: &[&str]) {
        let status = quiet_git()
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    pub fn write(&self, file: &str, content: &str) {
        let path = self.work().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub fn commit(&self, message: &str) {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
    }

    /// What `actions/checkout` gives a pull request: the merge of the branch, changed by
    /// `change`, into `main`.
    pub fn pull_request(&self, change: impl FnOnce(&Repo)) {
        self.git(&["checkout", "--quiet", "-b", "change"]);
        change(self);
        self.commit("change");
        self.git(&["checkout", "--quiet", "main"]);
        self.git(&["merge", "--quiet", "--no-ff", "-m", "merge", "change"]);
    }

    /// The same checkout without its history: the merge commit's parents are missing.
    pub fn shallow(&self) -> Repo {
        let shallow = Repo(self.0.join("shallow"));
        fs::create_dir_all(&shallow.0).unwrap();
        let url = format!("file://{}", self.work().canonicalize().unwrap().display());
        shallow.git_in(&shallow.0, &["clone", "--quiet", "--depth=1", &url, "work"]);
        shallow
    }

    /// The value the script `script` writes to `$GITHUB_OUTPUT` as `key`, its only output, for
    /// this checkout.
    pub fn output(&self, script: &str, key: &str, event: &str, base: &str) -> String {
        let output = self.0.join("output");
        let _ = fs::remove_file(&output);
        let done = Command::new("sh")
            .arg(workspace_root().join(script))
            .current_dir(self.work())
            .env("GITHUB_EVENT_NAME", event)
            .env("GITHUB_BASE_REF", base)
            .env("GITHUB_OUTPUT", &output)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            done.status.success(),
            "{script}: {}",
            String::from_utf8_lossy(&done.stderr)
        );
        let written = fs::read_to_string(output).unwrap();
        written
            .trim_end()
            .strip_prefix(&format!("{key}="))
            .unwrap_or_else(|| panic!("unexpected output: {written:?}"))
            .to_string()
    }
}

pub fn read(relative: &str) -> String {
    fs::read_to_string(workspace_root().join(relative))
        .unwrap_or_else(|e| panic!("cannot read {relative}: {e}"))
}

pub fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The lines nested below the line `header` (given with its indentation), without comments
/// and blank lines.
pub fn block<'a>(lines: &[&'a str], header: &str) -> Vec<&'a str> {
    let start = lines
        .iter()
        .position(|l| *l == header)
        .unwrap_or_else(|| panic!("no line {header:?}"));
    lines[start + 1..]
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .take_while(|l| indent(l) > indent(header))
        .collect()
}

/// The lines of the job `id` in the workflow file `workflow`.
pub fn job(workflow: &str, id: &str) -> Vec<String> {
    let workflow = read(workflow);
    let lines: Vec<&str> = workflow.lines().collect();
    block(&lines, &format!("  {id}:"))
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// The job's own `key: value` line.
pub fn field(job: &[String], key: &str) -> Option<String> {
    job.iter()
        .find_map(|l| l.strip_prefix(&format!("    {key}: ")))
        .map(str::to_string)
}

/// The lines of the job's step `name`.
pub fn step(job: &[String], name: &str) -> Vec<String> {
    let lines: Vec<&str> = job.iter().map(String::as_str).collect();
    block(&lines, &format!("      - name: {name}"))
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// The shell script of the only `run: |` step of a job, or of one step.
pub fn run_script(job: &[String]) -> String {
    let lines: Vec<&str> = job.iter().map(String::as_str).collect();
    block(&lines, "        run: |")
        .iter()
        .map(|l| format!("{}\n", l.trim_start()))
        .collect()
}

/// The workflow files with a job that reports as the check `check`.
pub fn workflows_that_report_as(check: &str) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(workspace_root().join(".github/workflows")).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(&path).unwrap();
        let jobs = text.lines().skip_while(|l| *l != "jobs:").skip(1);
        for line in jobs {
            let id = indent(line) == 2 && line.trim() == format!("{check}:");
            let name = indent(line) == 4 && line.trim() == format!("name: {check}");
            if id || name {
                found.push(file.clone());
            }
        }
    }
    found
}
