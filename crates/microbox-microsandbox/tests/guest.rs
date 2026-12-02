//! L1: the fixed commands the adapter runs inside the box, and where it finds a box's runtime
//! log on the host. No KVM needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use microbox::{AgentCommand, BoxId};
use microbox_microsandbox::{
    ENTRYPOINT, GuestCommand, WORKSPACE, agent_command, box_home, box_name, collect_patch_command,
    copy_in_command, new_box_name, runtime_log_path,
};

#[test]
fn the_agent_command_runs_through_the_image_entrypoint_as_a_single_shell_argument() {
    let task = AgentCommand::new("echo 'hi' && rm -rf \"$HOME\"; $(id)");
    let cmd = agent_command(&task);
    assert_eq!(
        cmd,
        GuestCommand {
            program: ENTRYPOINT.to_owned(),
            args: vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "echo 'hi' && rm -rf \"$HOME\"; $(id)".to_owned(),
            ],
            cwd: WORKSPACE.to_owned(),
        }
    );
}

#[test]
fn copy_in_keeps_a_root_only_copy_of_the_base_and_unpacks_it_into_the_workspace() {
    let cmd = copy_in_command();
    assert_eq!(cmd.program, "/bin/sh");
    assert_eq!(cmd.args[0], "-c");
    let script = &cmd.args[1];
    assert!(script.starts_with("set -eu\n"), "{script}");
    // The archive arrives on stdin and is kept where the agent cannot change it: the baseline
    // the patch is diffed against.
    assert!(script.contains("umask 077"), "{script}");
    assert!(
        script.contains("cat > /var/lib/microbox/base.tar"),
        "{script}"
    );
    assert!(
        script.contains("tar -x -f /var/lib/microbox/base.tar -C /workspace"),
        "{script}"
    );
    // The unprivileged agent user owns its copy, when the image has one.
    assert!(
        script.contains("chown -R agent:agent /workspace"),
        "{script}"
    );
}

#[test]
fn the_patch_is_diffed_against_the_root_only_baseline_with_git_features_off() {
    let cmd = collect_patch_command();
    assert_eq!(cmd.program, "/bin/sh");
    let script = &cmd.args[1];
    assert!(script.starts_with("set -eu\n"), "{script}");
    // The git directory lives outside the workspace, so the agent's own `.git` (config,
    // hooks, a rewritten history) plays no part.
    assert!(
        script.contains("GIT_DIR=/var/lib/microbox/baseline.git"),
        "{script}"
    );
    assert!(script.contains("GIT_CONFIG_NOSYSTEM=1"), "{script}");
    assert!(script.contains("core.hooksPath=/dev/null"), "{script}");
    for flag in ["--binary", "--no-ext-diff", "--no-textconv", "--no-color"] {
        assert!(script.contains(flag), "{flag} missing: {script}");
    }
}

#[test]
fn box_names_are_fresh_and_only_such_names_are_accepted_as_box_ids() {
    let a = new_box_name();
    let b = new_box_name();
    assert_ne!(a, b);
    assert!(
        a.starts_with("microbox-") && a.len() == "microbox-".len() + 16,
        "{a}"
    );
    assert_eq!(box_name(&BoxId::new(a.clone())).unwrap(), a);

    // A box id read back from the state directory must not lead the adapter anywhere else.
    for bad in [
        "../../etc",
        "microbox-../x",
        "microbox-0123456789abcdeg",
        "microbox-0123456789ABCDEF",
        "other-0123456789abcdef",
        "",
    ] {
        assert!(box_name(&BoxId::new(bad)).is_err(), "{bad} accepted");
    }
}

#[test]
fn each_box_has_its_own_runtime_home_with_a_short_path() {
    // The box's whole runtime state (catalog database with the secret values, sandbox
    // directory, logs, TLS CA) lives in its own home and goes away with the box (INV-23).
    // Short, because the runtime derives Unix socket paths from it.
    assert_eq!(
        box_home(
            Path::new("/home/u/.microsandbox"),
            "microbox-0123456789abcdef"
        ),
        Path::new("/home/u/.microsandbox/mb/0123456789abcdef")
    );
}

#[test]
fn the_runtime_log_of_a_box_lies_in_its_sandbox_directory_in_its_home() {
    assert_eq!(
        runtime_log_path(
            Path::new("/home/u/.microsandbox/mb/0123456789abcdef"),
            "microbox-0123456789abcdef"
        ),
        Path::new(
            "/home/u/.microsandbox/mb/0123456789abcdef/sandboxes/microbox-0123456789abcdef/logs/runtime.log"
        )
    );
}
