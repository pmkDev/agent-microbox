//! Traps for the tests of what git starts: a repository whose config names a program that writes a
//! file when it is started.
//!
//! Some machines put a script named `git` in front of git that ignores such config. There the
//! traps would look harmless, so the tests run themselves again without it.

// Not every test that has `mod support` sets traps.
#![allow(unused_imports, unused_macros)]

use std::path::{Path, PathBuf};
use std::process::Command;

use super::quiet_git::quiet_git;
use super::{TempDir, fixture_repo, git, script};

/// Every hook git has, client and server side.
pub const HOOKS: [&str; 21] = [
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "post-receive",
    "post-update",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "post-index-change",
];

pub fn hooks_in(dir: &Path, program: &str) {
    std::fs::create_dir_all(dir).unwrap();
    for hook in HOOKS {
        let link = dir.join(hook);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(program, link).unwrap();
    }
}

/// A repository to set a trap in.
pub struct Trapped {
    pub dir: TempDir,
    pub repo: PathBuf,
    /// The program that no one may start.
    pub program: String,
    started: PathBuf,
}

impl Trapped {
    pub fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        let repo = fixture_repo(&dir);
        let started = dir.path().join("started");
        let program = script(
            &dir,
            "trap",
            &format!("echo \"$0 $*\" >> '{}'\nexit 1", started.display()),
        );
        let trapped = Self {
            program: program.to_str().unwrap().to_owned(),
            dir,
            repo,
            started,
        };
        trapped.config("user.name", "Ada Example");
        trapped.config("user.email", "ada@example.invalid");
        trapped
    }

    pub fn config(&self, key: &str, value: &str) {
        git(&self.repo, &["config", "--add", key, value]);
    }

    /// Commits `files` to the base, before the trap is set.
    pub fn commit(&self, files: &[(&str, &str)]) {
        for (name, content) in files {
            std::fs::write(self.repo.join(name), content).unwrap();
            git(&self.repo, &["add", name]);
        }
        git(&self.repo, &["commit", "-q", "-m", "more"]);
    }

    pub fn forget_starts(&self) {
        let _ = std::fs::remove_file(&self.started);
    }

    /// Whether the git that the traps run with has hooks in its config.
    pub fn git_has_config_hooks(&self) -> bool {
        let version = git(&self.repo, &["version"]);
        let minor = version
            .trim_start_matches("git version 2.")
            .split('.')
            .next();
        minor.unwrap().parse::<u32>().unwrap() >= 54
    }

    pub fn starts(&self) -> String {
        std::fs::read_to_string(&self.started).unwrap_or_default()
    }

    /// Asserts that the trap works: `git <args>`, as a developer runs it in the repository,
    /// starts the program. Only the repository's config counts, but all of it.
    pub fn assert_sprung_by(&self, args: &[&str]) {
        self.assert_sprung(quiet_git().args(args));
    }

    pub fn assert_sprung(&self, command: &mut Command) {
        let _ = std::fs::remove_file(&self.started);
        let input = self.dir.path().join("credential");
        std::fs::write(&input, "protocol=https\nhost=example.invalid\n\n").unwrap();
        let out = command
            .current_dir(&self.repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("TERM", "xterm")
            .env_remove("GIT_EDITOR")
            .env_remove("GIT_PAGER")
            .stdin(std::fs::File::open(input).unwrap())
            .output()
            .unwrap();
        assert_ne!(self.starts(), "", "no trap: {command:?}: {out:?}");
    }
}

/// Runs `test` with a `git` on `PATH` that is git and not a script around it.
pub fn with_plain_git(name: &str, test: impl FnOnce()) {
    let is_script = |git: &Path| std::fs::read(git).is_ok_and(|bytes| bytes.starts_with(b"#!"));
    let path = std::env::var_os("PATH").unwrap();
    let (scripts, plain): (Vec<_>, Vec<_>) =
        std::env::split_paths(&path).partition(|dir| is_script(&dir.join("git")));
    if scripts.is_empty() {
        return test();
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env("PATH", std::env::join_paths(plain).unwrap())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("1 passed"), "`{name}` did not run: {text}");
}

macro_rules! traps {
    ($(fn $name:ident($trapped:ident) $body:block)*) => {
        $(
            #[test]
            fn $name() {
                support::traps::with_plain_git(stringify!($name), || {
                    let $trapped = Trapped::new(stringify!($name));
                    $body
                });
            }
        )*
    };
}

pub(crate) use traps;
