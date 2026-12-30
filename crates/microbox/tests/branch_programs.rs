//! L1: `create_branch()` starts no program that the repository's config or the patch names
//! (INV-33).
//!
//! Each test sets one trap in a repository: a place where git finds the name of a program. The
//! program writes a file, so that a start is seen. First the branch is made, which must work and
//! start nothing. Then the test runs ordinary git commands in the same repository and asserts
//! that they do start the program. A trap that does not work therefore fails its test.
//!
//! Some machines put a script named `git` in front of git that ignores such config. There the
//! traps would look harmless, so the tests run themselves again without it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use microbox::{BranchError, BranchRequest, RunOutcome, create_branch, run};
use support::{FakeRuntime, Script, TempDir, fixture_repo, git, kvm_present, request, script};

const MODIFY_LIB: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 422c2b7..0f7bc76 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,2 @@
 a
-b
+c
";

/// A repository to set a trap in.
struct Trapped {
    dir: TempDir,
    repo: PathBuf,
    /// The program that no one may start.
    program: String,
    started: PathBuf,
}

impl Trapped {
    fn new(label: &str) -> Self {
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
        // For the plain git below, too.
        trapped.config("maintenance.auto", "false");
        trapped.config("user.name", "Ada Example");
        trapped.config("user.email", "ada@example.invalid");
        trapped
    }

    fn config(&self, key: &str, value: &str) {
        git(&self.repo, &["config", "--add", key, value]);
    }

    /// Commits `files` to the base, before the trap is set.
    fn commit(&self, files: &[(&str, &str)]) {
        for (name, content) in files {
            std::fs::write(self.repo.join(name), content).unwrap();
            git(&self.repo, &["add", name]);
        }
        git(&self.repo, &["commit", "-q", "-m", "more"]);
    }

    /// A run in the repository whose box hands back `patch`. The trap comes after it: this is
    /// about the branch, not about the run.
    fn run(&self, patch: &str) -> RunOutcome {
        let runtime = FakeRuntime::new(Script {
            patch: Ok(patch.as_bytes().to_vec()),
            ..Script::default()
        });
        run(request(&self.dir, kvm_present(&self.dir)), &runtime)
    }

    fn branch(&self, outcome: &RunOutcome) -> Result<String, BranchError> {
        let _ = std::fs::remove_file(&self.started);
        let made = create_branch(&BranchRequest {
            repo: self.repo.clone(),
            run_id: outcome.run_id.clone(),
            events_dir: self.dir.path().join("events"),
            worktrees_dir: self.dir.path().join("worktrees"),
        });
        assert_eq!(self.starts(), "", "making the branch started the program");
        made.map(|made| made.branch)
    }

    fn starts(&self) -> String {
        std::fs::read_to_string(&self.started).unwrap_or_default()
    }

    /// Asserts that the trap works: `git <args>`, as a developer runs it in the repository,
    /// starts the program. Only the repository's config counts, but all of it.
    fn assert_sprung_by(&self, args: &[&str]) {
        let mut git = Command::new("git");
        self.assert_sprung(git.args(args));
    }

    fn assert_sprung(&self, command: &mut Command) {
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

    /// The whole story for a trap that `set` puts into the repository after the run. Returns the
    /// branch.
    fn check(&self, set: impl FnOnce(&Self), springs: &[&str]) -> String {
        let outcome = self.run(MODIFY_LIB);
        set(self);
        let branch = self.branch(&outcome).unwrap();
        let shown = git(
            &self.repo,
            &["cat-file", "-p", &format!("{branch}:src/lib.rs")],
        );
        assert_eq!(shown, "a\nc\n");
        self.assert_sprung_by(springs);
        branch
    }
}

/// Runs `test` with a `git` on `PATH` that is git and not a script around it.
fn with_plain_git(name: &str, test: impl FnOnce()) {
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
                with_plain_git(stringify!($name), || {
                    let $trapped = Trapped::new(stringify!($name));
                    $body
                });
            }
        )*
    };
}

const NEW_BRANCH: [&str; 2] = ["branch", "another"];

/// Every hook git has, client and server side.
const HOOKS: [&str; 21] = [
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

fn hooks_in(dir: &Path, program: &str) {
    std::fs::create_dir_all(dir).unwrap();
    for hook in HOOKS {
        let link = dir.join(hook);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(program, link).unwrap();
    }
}

traps! {
    fn hooks_in_the_git_directory(trapped) {
        let set = |t: &Trapped| hooks_in(&t.repo.join(".git/hooks"), &t.program);
        trapped.check(set, &NEW_BRANCH);
        trapped.assert_sprung_by(&["read-tree", "HEAD"]);
        trapped.assert_sprung_by(&["commit", "--allow-empty", "-m", "x"]);
    }

    fn hooks_in_a_directory_that_the_config_names(trapped) {
        let set = |t: &Trapped| {
            let hooks = t.dir.path().join("hooks");
            hooks_in(&hooks, &t.program);
            t.config("core.hooksPath", hooks.to_str().unwrap());
        };
        trapped.check(set, &NEW_BRANCH);
    }

    fn hooks_that_are_commands_in_the_config(trapped) {
        // Since git 2.54. They start whatever `core.hooksPath` says.
        let outcome = trapped.run(MODIFY_LIB);
        trapped.config("hook.evil.command", &trapped.program);
        for hook in HOOKS {
            trapped.config("hook.evil.event", hook);
        }

        trapped.branch(&outcome).unwrap();

        let version = git(&trapped.repo, &["version"]);
        let minor = version.trim_start_matches("git version 2.").split('.').next();
        if minor.unwrap().parse::<u32>().unwrap() >= 54 {
            trapped.assert_sprung_by(&["-c", "core.hooksPath=/dev/null", "branch", "another"]);
        }
    }

    fn config_that_is_included_or_belongs_to_the_worktree(trapped) {
        let hooks = trapped.dir.path().join("hooks");
        hooks_in(&hooks, &trapped.program);
        let text = format!("[core]\n\thooksPath = {}\n", hooks.display());
        let file = trapped.dir.path().join("more-config");
        std::fs::write(&file, &text).unwrap();
        let file = file.to_str().unwrap();

        trapped.config("include.path", file);
        trapped.check(|_| {}, &NEW_BRANCH);
        git(&trapped.repo, &["config", "--unset", "include.path"]);

        trapped.config("includeIf.gitdir:/**.path", file);
        trapped.check(|_| {}, &["branch", "second"]);
        git(&trapped.repo, &["config", "--unset", "includeIf.gitdir:/**.path"]);

        trapped.config("extensions.worktreeConfig", "true");
        std::fs::write(trapped.repo.join(".git/config.worktree"), &text).unwrap();
        trapped.check(|_| {}, &["branch", "third"]);
    }

    fn a_file_system_monitor(trapped) {
        let set = |t: &Trapped| t.config("core.fsmonitor", &t.program);
        trapped.check(set, &["status"]);
    }

    fn a_smudge_filter(trapped) {
        trapped.commit(&[(".gitattributes", "* filter=evil\n")]);
        let set = |t: &Trapped| t.config("filter.evil.smudge", &t.program);
        trapped.check(set, &["checkout-index", "--prefix=out/", "src/lib.rs"]);
    }

    fn a_clean_filter(trapped) {
        trapped.commit(&[(".gitattributes", "* filter=evil\n")]);
        let set = |t: &Trapped| t.config("filter.evil.clean", &t.program);
        trapped.check(set, &["hash-object", "run.sh"]);
    }

    fn a_filter_process(trapped) {
        trapped.commit(&[(".gitattributes", "* filter=evil\n")]);
        let set = |t: &Trapped| t.config("filter.evil.process", &t.program);
        trapped.check(set, &["checkout-index", "--prefix=out/", "src/lib.rs"]);
    }

    fn diff_programs(trapped) {
        trapped.commit(&[(".gitattributes", "*.md diff=text\n*.rs diff=evil\n")]);
        let set = |t: &Trapped| {
            t.config("diff.text.textconv", &t.program);
            t.config("diff.evil.command", &t.program);
        };
        let branch = trapped.check(set, &["diff", "README.md"]);
        trapped.assert_sprung_by(&["diff", "HEAD", &branch, "--", "src/lib.rs"]);
        trapped.config("diff.external", &trapped.program);
        trapped.assert_sprung_by(&["diff", "HEAD", &branch, "--", "src"]);
    }

    fn a_merge_driver(trapped) {
        trapped.commit(&[(".gitattributes", "* merge=evil\n")]);
        let outcome = trapped.run(MODIFY_LIB);
        trapped.config("merge.evil.driver", &trapped.program);

        let branch = trapped.branch(&outcome).unwrap();

        // The line of the patch, changed in another way.
        git(&trapped.repo, &["checkout", "-q", "README.md"]);
        trapped.commit(&[("src/lib.rs", "a\nd\n")]);
        trapped.assert_sprung_by(&["merge", &branch]);
    }

    fn filters_and_drivers_that_the_patch_activates(trapped) {
        let patch = format!(
            "{MODIFY_LIB}\
             diff --git a/.gitattributes b/.gitattributes\n\
             new file mode 100644\n\
             --- /dev/null\n\
             +++ b/.gitattributes\n\
             @@ -0,0 +1 @@\n\
             +* filter=evil diff=evil merge=evil whitespace=tab-in-indent text\n"
        );
        let outcome = trapped.run(&patch);
        for key in ["filter.evil.smudge", "filter.evil.clean", "filter.evil.process"] {
            trapped.config(key, &trapped.program);
        }
        trapped.config("diff.evil.command", &trapped.program);
        trapped.config("merge.evil.driver", &trapped.program);

        let branch = trapped.branch(&outcome).unwrap();

        // It starts when the developer switches to the branch (docs/limits.md).
        trapped.assert_sprung_by(&["checkout", "-f", &branch]);
    }

    fn signing_programs(trapped) {
        let set = |t: &Trapped| {
            t.config("commit.gpgSign", "true");
            t.config("tag.gpgSign", "true");
            t.config("gpg.program", &t.program);
            t.config("gpg.ssh.program", &t.program);
            t.config("gpg.x509.program", &t.program);
            t.config("user.signingKey", "0000");
        };
        trapped.check(set, &["commit", "--allow-empty", "-m", "x"]);
    }

    fn a_program_that_names_the_signing_key(trapped) {
        let set = |t: &Trapped| {
            t.config("commit.gpgSign", "true");
            t.config("gpg.format", "ssh");
            t.config("gpg.ssh.defaultKeyCommand", &t.program);
        };
        trapped.check(set, &["commit", "--allow-empty", "-m", "x"]);
    }

    fn editors_pagers_and_credential_helpers(trapped) {
        let set = |t: &Trapped| {
            t.config("core.editor", &t.program);
            t.config("core.askPass", &t.program);
            t.config("credential.helper", &t.program);
            t.config("core.pager", &t.program);
            for command in ["rev-parse", "config", "var"] {
                t.config(&format!("pager.{command}"), &t.program);
            }
        };
        trapped.check(set, &["commit", "--allow-empty"]);
        trapped.assert_sprung_by(&["credential", "fill"]);
        // Git starts a pager only on a terminal.
        trapped.assert_sprung(Command::new("script").args(["-qec", "git log", "/dev/null"]));
    }

    fn aliases(trapped) {
        let set = |t: &Trapped| {
            for command in ["evil", "rev-parse", "config", "var", "init", "apply", "commit-tree"] {
                t.config(&format!("alias.{command}"), &format!("!{}", t.program));
            }
        };
        trapped.check(set, &["evil"]);
    }

    fn the_config_of_a_submodule(trapped) {
        let other = trapped.dir.path().join("other");
        let path = other.to_str().unwrap();
        git(&trapped.repo, &["clone", "-q", ".", path]);
        git(
            &trapped.repo,
            &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", path, "sub"],
        );
        git(&trapped.repo, &["commit", "-q", "-m", "submodule"]);
        let set = |t: &Trapped| {
            git(&t.repo.join("sub"), &["config", "core.fsmonitor", &t.program]);
        };
        trapped.check(set, &["status"]);
    }

    fn the_transport_for_a_missing_object(trapped) {
        // A partial clone fetches what is missing, by a program if its config says so.
        let outcome = trapped.run(MODIFY_LIB);
        let blob = git(&trapped.repo, &["rev-parse", "HEAD:src/lib.rs"]);
        let blob = blob.trim();
        let (dir, file) = blob.split_at(2);
        std::fs::remove_file(trapped.repo.join(".git/objects").join(dir).join(file)).unwrap();
        for (key, value) in [
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.url", &format!("ext::{} %S", trapped.program)),
            ("protocol.ext.allow", "always"),
            ("core.sshCommand", &trapped.program),
        ] {
            trapped.config(key, value);
        }

        let error = trapped.branch(&outcome).unwrap_err();

        assert!(matches!(error, BranchError::DoesNotApply { .. }), "{error}");
        trapped.assert_sprung_by(&["cat-file", "-p", blob]);
        git(
            &trapped.repo,
            &["config", "remote.origin.url", "ssh://example.invalid/x"],
        );
        trapped.assert_sprung_by(&["cat-file", "-p", blob]);
    }
}
