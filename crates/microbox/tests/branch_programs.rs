//! L1: `create_branch()` starts no program that the repository's config or the patch names
//! (INV-33).
//!
//! Each test sets one trap in a repository: a place where git finds the name of a program. The
//! program writes a file, so that a start is seen. First the branch is made, which must work and
//! start nothing. Then the test runs ordinary git commands in the same repository and asserts
//! that they do start the program. A trap that does not work therefore fails its test.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::process::Command;

use microbox::{BranchError, BranchRequest, RunOutcome, create_branch, run};
use support::traps::{HOOKS, Trapped, hooks_in, traps};
use support::{FakeRuntime, Script, git, kvm_present, request};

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

/// What the tests of `create_branch` do with a [`Trapped`] repository.
trait Branching {
    fn run(&self, patch: &str) -> RunOutcome;
    fn branch(&self, outcome: &RunOutcome) -> Result<String, BranchError>;
    fn check(&self, set: impl FnOnce(&Self), springs: &[&str]) -> String;
}

impl Branching for Trapped {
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
        self.forget_starts();
        let made = create_branch(&BranchRequest {
            repo: self.repo.clone(),
            run_id: outcome.run_id.clone(),
            events_dir: self.dir.path().join("events"),
            worktrees_dir: self.dir.path().join("worktrees"),
        });
        assert_eq!(self.starts(), "", "making the branch started the program");
        made.map(|made| made.branch)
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

const NEW_BRANCH: [&str; 2] = ["branch", "another"];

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

        if trapped.git_has_config_hooks() {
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
