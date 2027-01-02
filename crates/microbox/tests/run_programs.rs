//! L1: `run()` starts no program that the repository's git config names (INV-33, #152).
//!
//! Each test sets one trap in a repository: a place where git finds the name of a program. The
//! program writes a file, so that a start is seen. The run must work and start nothing. Then the
//! test runs ordinary git commands in the same repository and asserts that they do start the
//! program. A trap that does not work therefore fails its test.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::{
    RunOutcome, RunStatus, UntrustedPatch, Workspace, apply_in_clean_checkout, run, validate_patch,
};
use serde_json::{Value, json};
use support::traps::{HOOKS, Trapped, hooks_in, traps};
use support::{FakeRuntime, Script, extract_tar, git, kvm_present, read_events, request};

/// Runs in the trapped repository and checks that nothing was started. Returns the outcome and
/// the files that the box got.
fn run_there(t: &Trapped) -> (RunOutcome, std::path::PathBuf) {
    t.forget_starts();
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(request(&t.dir, kvm_present(&t.dir)), &runtime);
    assert_eq!(t.starts(), "", "the run started the program");
    assert_eq!(outcome.status, RunStatus::Succeeded);
    let files = t.dir.path().join(format!("box-{}", outcome.run_id));
    let files = extract_tar(&runtime.archive(), &files);
    (outcome, files)
}

fn filter_events(outcome: &RunOutcome) -> Vec<Value> {
    read_events(outcome.events_file.as_ref().unwrap())
        .into_iter()
        .filter(|e| e["type"] == "filters_not_run")
        .collect()
}

fn read(files: &std::path::Path, name: &str) -> String {
    std::fs::read_to_string(files.join(name)).unwrap()
}

traps! {
    fn hooks_in_the_git_directory(trapped) {
        hooks_in(&trapped.repo.join(".git/hooks"), &trapped.program);

        run_there(&trapped);

        trapped.assert_sprung_by(&["commit", "--allow-empty", "-m", "x"]);
    }

    fn hooks_that_are_commands_in_the_config(trapped) {
        // Since git 2.54. They start whatever `core.hooksPath` says.
        trapped.config("hook.evil.command", &trapped.program);
        for hook in HOOKS {
            trapped.config("hook.evil.event", hook);
        }

        run_there(&trapped);

        if trapped.git_has_config_hooks() {
            trapped.assert_sprung_by(&["-c", "core.hooksPath=/dev/null", "branch", "another"]);
        }
    }

    fn a_smudge_filter_is_not_run_and_the_box_gets_what_git_stores(trapped) {
        trapped.commit(&[(".gitattributes", "src/* filter=evil\n")]);
        trapped.config("filter.evil.smudge", &trapped.program);

        let (outcome, files) = run_there(&trapped);

        assert_eq!(read(&files, "src/lib.rs"), "a\nb\n");
        let events = filter_events(&outcome);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["filters"], json!(["evil"]));
        assert_eq!(events[0]["files"], 1);
        assert_eq!(events[0]["paths"], json!(["src/lib.rs"]));
        trapped.assert_sprung_by(&["checkout-index", "--prefix=out/", "src/lib.rs"]);
    }

    fn a_filter_process_is_not_run(trapped) {
        trapped.commit(&[(".gitattributes", "* filter=evil\n")]);
        trapped.config("filter.evil.process", &trapped.program);

        run_there(&trapped);

        trapped.assert_sprung_by(&["checkout-index", "--prefix=out/", "src/lib.rs"]);
    }

    fn a_repository_with_git_lfs_gets_its_pointer_files_and_is_told_so(trapped) {
        let pointer = "version https://git-lfs.github.com/spec/v1\n\
                       oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n\
                       size 12345\n";
        trapped.commit(&[
            (".gitattributes", "*.bin filter=lfs diff=lfs merge=lfs -text\n"),
            ("model.bin", pointer),
        ]);
        // What `git lfs install` writes, here with the trap in place of `git-lfs`.
        trapped.config("filter.lfs.smudge", &trapped.program);
        trapped.config("filter.lfs.process", &trapped.program);
        trapped.config("filter.lfs.required", "true");

        let (outcome, files) = run_there(&trapped);

        assert_eq!(read(&files, "model.bin"), pointer);
        let events = filter_events(&outcome);
        assert_eq!(events[0]["filters"], json!(["lfs"]));
        assert_eq!(events[0]["paths"], json!(["model.bin"]));
        assert_eq!(
            outcome.warnings,
            ["warning: no git filter is run, not `lfs` either. The box had model.bin as git \
              stores it: of a file in Git LFS it had the pointer, not the content"]
        );
        trapped.assert_sprung_by(&["checkout-index", "--prefix=out/", "model.bin"]);
    }

    fn a_repository_without_filters_is_not_told_about_them(trapped) {
        trapped.commit(&[(".gitattributes", "*.md -filter\n*.rs text\n")]);

        let (outcome, _) = run_there(&trapped);

        assert_eq!(filter_events(&outcome), Vec::<Value>::new());
        assert_eq!(outcome.warnings, Vec::<String>::new());
    }

    fn the_attributes_of_the_commit_still_apply(trapped) {
        trapped.commit(&[(".gitattributes", "*.md text eol=crlf\n")]);

        let (_, files) = run_there(&trapped);

        assert_eq!(read(&files, "README.md"), "base readme\r\n");
    }

    fn the_transport_for_a_missing_object(trapped) {
        // A partial clone fetches what is missing, by a program if its config says so.
        let blob = git(&trapped.repo, &["rev-parse", "HEAD:src/lib.rs"]);
        let blob = blob.trim();
        let (dir, file) = blob.split_at(2);
        std::fs::remove_file(trapped.repo.join(".git/objects").join(dir).join(file)).unwrap();
        for (key, value) in [
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.url", &format!("ext::{} %S", trapped.program)),
            ("protocol.ext.allow", "always"),
        ] {
            trapped.config(key, value);
        }
        trapped.forget_starts();

        let runtime = FakeRuntime::new(Script::default());
        let outcome = run(request(&trapped.dir, kvm_present(&trapped.dir)), &runtime);

        assert_eq!(trapped.starts(), "", "the run started the program");
        assert!(matches!(outcome.status, RunStatus::InternalError(_)), "{outcome:?}");
        assert!(!runtime.started());
        trapped.assert_sprung_by(&["cat-file", "-p", blob]);
    }

    fn a_clone_that_borrows_its_objects(trapped) {
        // `git clone --shared` names the other object store in `objects/info/alternates`,
        // also with a path relative to `objects`.
        let clone = trapped.dir.path().join("clone");
        let path = clone.to_str().unwrap();
        git(&trapped.repo, &["clone", "-q", "--shared", ".", path]);
        std::fs::write(clone.join(".git/objects/info/alternates"), "../../../repo/.git/objects\n").unwrap();
        let runtime = FakeRuntime::new(Script::default());
        let mut request = request(&trapped.dir, kvm_present(&trapped.dir));
        request.workspace.base.repo = clone;

        let outcome = run(request, &runtime);

        assert_eq!(outcome.status, RunStatus::Succeeded);
        let files = extract_tar(&runtime.archive(), &trapped.dir.path().join("box"));
        assert_eq!(read(&files, "src/lib.rs"), "a\nb\n");
    }

    fn applying_a_patch_in_a_clean_checkout(trapped) {
        trapped.commit(&[(".gitattributes", "* filter=evil\n")]);
        trapped.config("filter.evil.smudge", &trapped.program);
        trapped.config("filter.evil.clean", &trapped.program);
        hooks_in(&trapped.repo.join(".git/hooks"), &trapped.program);
        trapped.forget_starts();
        let base = Workspace::create(&trapped.repo, "HEAD", &trapped.dir.path().join("wt"))
            .unwrap()
            .base()
            .clone();
        let patch = "diff --git a/src/lib.rs b/src/lib.rs\n\
                     --- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n a\n-b\n+c\n";
        let patch = validate_patch(UntrustedPatch::new(patch.into()), 1 << 20).unwrap();
        let dest = trapped.dir.path().join("review");

        apply_in_clean_checkout(&trapped.repo, &base, &patch, &dest).unwrap();

        assert_eq!(trapped.starts(), "", "applying the patch started the program");
        assert_eq!(read(&dest, "src/lib.rs"), "a\nc\n");
        trapped.assert_sprung_by(&["checkout-index", "--prefix=out/", "src/lib.rs"]);
    }

    fn a_repository_with_many_files_does_not_hang_the_run(trapped) {
        // More names, and answers about them, than the pipes to and from git hold.
        std::fs::create_dir(trapped.repo.join("many")).unwrap();
        for n in 0..5000 {
            std::fs::write(trapped.repo.join(format!("many/a-file-with-a-long-name-{n}")), "").unwrap();
        }
        git(&trapped.repo, &["add", "many"]);
        git(&trapped.repo, &["commit", "-q", "-m", "many"]);
        let request = request(&trapped.dir, kvm_present(&trapped.dir));
        let (done, finished) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let runtime = FakeRuntime::new(Script::default());
            done.send(run(request, &runtime).status).unwrap();
        });

        let status = finished.recv_timeout(std::time::Duration::from_secs(60));
        assert_eq!(status, Ok(RunStatus::Succeeded), "the run hangs or failed");
    }

    fn the_transport_for_a_missing_policy_file(trapped) {
        trapped.commit(&[(".microbox.toml", "schema_version = 1\n")]);
        let blob = git(&trapped.repo, &["rev-parse", "HEAD:.microbox.toml"]);
        let blob = blob.trim();
        let (dir, file) = blob.split_at(2);
        std::fs::remove_file(trapped.repo.join(".git/objects").join(dir).join(file)).unwrap();
        for (key, value) in [
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.url", &format!("ext::{} %S", trapped.program)),
            ("protocol.ext.allow", "always"),
        ] {
            trapped.config(key, value);
        }
        trapped.forget_starts();
        let runtime = FakeRuntime::new(Script::default());
        let mut request = request(&trapped.dir, kvm_present(&trapped.dir));
        request.policy.base = Some(request.workspace.base.clone());

        let outcome = run(request, &runtime);

        assert_eq!(trapped.starts(), "", "reading the policy started the program");
        assert!(!runtime.started(), "{outcome:?}");
        trapped.assert_sprung_by(&["cat-file", "-p", blob]);
    }
}
