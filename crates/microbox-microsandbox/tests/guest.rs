//! L1: the fixed commands the adapter runs inside the box, and where it finds a box's runtime
//! log on the host. No KVM needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use microbox::{
    AgentCommand, AgentRecipe, BoxId, CLAUDE_CODE, CopyIn, OwnerLock, RecipeFields, RootFile,
    Toolchain,
};
use microbox_microsandbox::{
    ENTRYPOINT, GuestCommand, HostServicePlan, WORKSPACE, abandoned_boxes, agent_command,
    agent_command_with_toolchains, agent_dir, box_home, box_lock, box_name, collect_patch_command,
    copy_in_command, login_state_command, new_box_name, parse_login_state, runtime_log_path,
    toolchain_dir,
};

#[test]
fn the_agent_command_runs_through_the_image_entrypoint_as_a_single_shell_argument() {
    let task = AgentCommand::new("echo 'hi' && rm -rf \"$HOME\"; $(id)");
    let cmd = agent_command(&task, None);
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

/// Tasks that a shell on the way would change.
const TASKS: [&str; 5] = [
    "say \"hi\" and 'bye'",
    "$(touch /tmp/ran) `touch /tmp/ran` $HOME ; exit 1",
    "first line\nsecond line\n",
    "--dangerous-looking option",
    "",
];

#[test]
fn the_task_of_an_agent_bundle_is_exactly_one_argument_and_no_shell_reads_it() {
    for task in TASKS {
        let command = CLAUDE_CODE.command_for(task);
        let cmd = agent_command(&command, None);
        assert_eq!(
            (cmd.program.as_str(), cmd.cwd.as_str()),
            (ENTRYPOINT, WORKSPACE)
        );
        assert_eq!(cmd.args[0], "claude");
        assert_eq!(cmd.args[1..cmd.args.len() - 1], *CLAUDE_CODE.args);
        assert_eq!(cmd.args[cmd.args.len() - 1], task);
        // What ends the options comes right before it, so a leading dash starts none.
        assert_eq!(cmd.args[cmd.args.len() - 2], "--");
    }
}

#[test]
fn with_toolchains_a_real_shell_hands_the_task_on_as_the_same_one_argument() {
    let dir = std::env::temp_dir().join(format!("microbox-guest-argv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let profile = dir.join("toolchains.sh");
    std::fs::write(&profile, format!("PATH='{}':$PATH\n", dir.display())).unwrap();
    // Stands for the program `claude`: prints its arguments, each with a NUL after it.
    let claude = dir.join("claude");
    std::fs::write(&claude, "#!/bin/sh\nprintf '%s\\0' \"$@\"\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    for task in TASKS {
        let cmd = agent_command_with_toolchains(&CLAUDE_CODE.command_for(task), None);
        let script = cmd.args[2].replace(
            "/etc/profile.d/microbox-toolchains.sh",
            profile.to_str().unwrap(),
        );
        let out = std::process::Command::new(&cmd.args[0])
            .arg(&cmd.args[1])
            .arg(script)
            .args(&cmd.args[3..])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let mut expected: Vec<&str> = CLAUDE_CODE.args.to_vec();
        expected.push(task);
        let printed = String::from_utf8(out.stdout).unwrap();
        let printed: Vec<&str> = printed.strip_suffix('\0').unwrap().split('\0').collect();
        assert_eq!(printed, expected);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn with_a_host_service_the_entrypoint_is_told_to_record_every_program_start_to_it() {
    // ADR-0014. An argument, not a variable: an image without a recorder fails to run it
    // instead of ignoring it.
    let task = AgentCommand::new("make test");
    let service = HostServicePlan {
        port: 8443,
        ca_cert: "/etc/microbox/hs/ca.pem".into(),
    };
    let cmd = agent_command(&task, Some(&service));
    assert_eq!(cmd.program, ENTRYPOINT);
    assert_eq!(
        cmd.args,
        ["--record-processes", "8443", "/bin/sh", "-c", "make test"]
    );
    assert_eq!(cmd.cwd, WORKSPACE);
}

#[test]
fn copy_in_keeps_a_root_only_copy_of_the_base_and_unpacks_it_into_the_workspace() {
    let cmd = copy_in_command(CopyIn::Workspace);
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
fn a_toolchain_is_unpacked_into_a_root_owned_directory_of_its_own() {
    let python = Toolchain::parse("python@3.13.18").unwrap();
    assert_eq!(
        toolchain_dir(&python),
        "/opt/microbox/toolchains/python/3.13.18"
    );
    let cmd = copy_in_command(CopyIn::Toolchain(&python));
    assert_eq!(cmd.program, "/bin/sh");
    let [flag, script, _, dir] = cmd.args.as_slice() else {
        panic!("{:?}", cmd.args);
    };
    assert_eq!(flag, "-c");
    // The directory is an argument; nothing of the toolchain is part of the script.
    assert_eq!(dir, "/opt/microbox/toolchains/python/3.13.18");
    assert!(!script.contains("python"), "{script}");
    assert!(script.starts_with("set -eu\n"), "{script}");
    for step in [
        "tar -x -z -o -f - -C \"$1\"",
        "find \"$1\" ! -type f ! -type d ! -type l",
        "chown -R -h root:root \"$1\"",
        "chmod -R u-s,g-s,go-w \"$1\"",
    ] {
        assert!(script.contains(step), "{step} missing: {script}");
    }
    assert!(!script.contains("/workspace"), "{script}");
}

#[test]
fn an_agent_bundle_is_unpacked_like_a_toolchain_and_started_through_a_launcher_of_root() {
    // INV-06, ADR-0017.
    let recipe = AgentRecipe::for_tests(RecipeFields {
        name: "some-agent",
        version: "1.2.3",
        program: "package/program",
        command: "some",
        env: &[("NO_UPDATE", "1"), ("CERTS", "/etc/ssl/certs/all.crt")],
        settings: RootFile {
            path: "/etc/some-agent/settings.json",
            content: "{\"questions\": false}",
        },
        ..*CLAUDE_CODE
    });
    assert_eq!(agent_dir(&recipe), "/opt/microbox/agents/some-agent/1.2.3");
    let cmd = copy_in_command(CopyIn::Agent(&recipe));
    assert_eq!((cmd.program.as_str(), cmd.cwd.as_str()), ("/bin/sh", "/"));
    assert_eq!(cmd.args[0], "-c");
    // Everything of the recipe is an argument, nothing is part of the script.
    assert_eq!(
        cmd.args[3..],
        [
            "/opt/microbox/agents/some-agent/1.2.3",
            "package/program",
            "/usr/local/bin/some",
            "#!/bin/sh\nexport NO_UPDATE='1'\nexport CERTS='/etc/ssl/certs/all.crt'\n\
             exec '/opt/microbox/agents/some-agent/1.2.3/package/program' \"$@\"\n",
            "/etc/some-agent/settings.json",
            "{\"questions\": false}",
        ]
    );
    let script = &cmd.args[1];
    assert!(!script.contains("some"), "{script}");
    // The archive is treated like that of a toolchain, up to the point where that goes on `PATH`.
    let python = Toolchain::parse("python@3.13.18").unwrap();
    let toolchain = copy_in_command(CopyIn::Toolchain(&python));
    let unpack = toolchain.args[1]
        .split_inclusive("chmod -R u-s,g-s,go-w \"$1\"\n")
        .next()
        .unwrap();
    assert!(script.starts_with(unpack), "{script}");
    // Root's, and readable for the agent. `agent_contract` (L2) shows the result in a box.
    for step in [
        "[ ! -L \"$dir\" ] || { echo \"$dir is a link\" >&2; exit 1; }",
        "install -d -o root -g root -m 0755 \"$dir\"",
        "chown root:root \"$2\"",
        "root_file 0755 \"$3\" \"$4\"",
        "root_file 0644 \"$5\" \"$6\"",
    ] {
        assert!(script.contains(step), "{step} missing: {script}");
    }
    assert!(!script.contains("/workspace"), "{script}");
}

#[test]
fn packages_are_unpacked_outside_the_workspace_for_the_agent() {
    let cmd = copy_in_command(CopyIn::Packages);
    assert_eq!(cmd.program, "/bin/sh");
    assert_eq!(cmd.args.len(), 2, "{:?}", cmd.args);
    let script = &cmd.args[1];
    assert!(script.starts_with("set -eu\n"), "{script}");
    for step in [
        "tar -x -o -f - -C /opt/microbox/packages",
        "chown -R -h agent:agent /opt/microbox/packages",
    ] {
        assert!(script.contains(step), "{step} missing: {script}");
    }
    // What is in the workspace would end up in the patch.
    assert!(!script.contains("/workspace"), "{script}");
}

#[test]
fn a_task_in_a_box_with_toolchains_still_is_one_argument_behind_the_entrypoint() {
    let task = AgentCommand::new("echo 'hi' && $(id)");
    let cmd = agent_command_with_toolchains(&task, None);
    assert_eq!(cmd.program, ENTRYPOINT);
    assert_eq!(cmd.cwd, WORKSPACE);
    assert_eq!(cmd.args[..2], ["/bin/sh", "-c"]);
    assert!(
        cmd.args[2].starts_with(". /etc/profile.d/microbox-toolchains.sh\n"),
        "{:?}",
        cmd.args
    );
    assert!(!cmd.args[2].contains("echo"), "{:?}", cmd.args);
    assert_eq!(cmd.args[3..], ["sh", "/bin/sh", "-c", "echo 'hi' && $(id)"]);

    // With a host service it is recorded like any other task.
    let service = HostServicePlan {
        port: 8443,
        ca_cert: "/etc/microbox/hs/ca.pem".into(),
    };
    let recorded = agent_command_with_toolchains(&task, Some(&service));
    assert_eq!(recorded.args[..2], ["--record-processes", "8443"]);
    assert_eq!(recorded.args[2..], cmd.args);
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
        a.starts_with("microbox-") && a.len() == "microbox-".len() + 8,
        "{a}"
    );
    // The second as versions up to 0.4.0 made them.
    for good in [a.as_str(), "microbox-0123456789abcdef"] {
        assert_eq!(box_name(&BoxId::new(good)).unwrap(), good);
    }

    // A box id read back from the state directory must not lead the adapter anywhere else.
    for bad in [
        "../../etc",
        "microbox-../x",
        "microbox-0123456789abcdeg",
        "microbox-0123456",
        "microbox-012345678",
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
        box_home(Path::new("/home/u/.microbox"), "microbox-01234567"),
        Path::new("/home/u/.microbox/01234567")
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

#[test]
fn a_box_home_is_guarded_by_a_lock_file_next_to_it() {
    assert_eq!(
        box_lock(Path::new("/home/u/.microbox"), "microbox-01234567"),
        Path::new("/home/u/.microbox/01234567.lock")
    );
}

fn temp_boxes(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "microbox-guest-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn box_homes_nobody_holds_are_leftovers_and_held_ones_are_not() {
    // INV-23: a CLI killed before it recorded its box leaves the home (with the secret value
    // in its catalog) behind; the next run finds it here. A live box's home is never listed.
    let boxes = temp_boxes("leftovers");
    let crashed = "microbox-00000000000000a1";
    let live = "microbox-00000000000000b2";
    let lock_only = "microbox-00000000000000c3";
    std::fs::create_dir_all(box_home(&boxes, crashed)).unwrap();
    // Its owner died: the lock file stays, the lock is gone.
    drop(OwnerLock::create(&box_lock(&boxes, crashed)).unwrap());
    let _held = OwnerLock::create(&box_lock(&boxes, live)).unwrap();
    std::fs::create_dir_all(box_home(&boxes, live)).unwrap();
    drop(OwnerLock::create(&box_lock(&boxes, lock_only)).unwrap());
    // Not a box home of this adapter: never touched.
    std::fs::create_dir_all(boxes.join("cache")).unwrap();

    let leftovers = abandoned_boxes(&boxes).unwrap();

    assert_eq!(
        leftovers,
        [BoxId::new(crashed), BoxId::new(lock_only)],
        "{leftovers:?}"
    );
    assert!(boxes.join("cache").exists());
    let _ = std::fs::remove_dir_all(&boxes);
}

#[test]
fn a_home_without_its_lock_file_is_a_leftover() {
    // Homes from before lock files existed.
    let boxes = temp_boxes("nolock");
    let name = "microbox-00000000000000d4";
    std::fs::create_dir_all(box_home(&boxes, name)).unwrap();

    assert_eq!(abandoned_boxes(&boxes).unwrap(), [BoxId::new(name)]);
    let _ = std::fs::remove_dir_all(&boxes);
}

#[test]
fn the_image_is_scanned_for_every_login_state_rule_as_root_outside_the_workspace() {
    // INV-24: one fixed script, run as root without the entrypoint before copy-in.
    let cmd = login_state_command();
    assert_eq!(cmd.program, "/bin/sh");
    assert_eq!(cmd.cwd, "/");
    let script = &cmd.args[1];
    for file in microbox::LOGIN_STATE_FILES {
        assert!(script.contains(&format!("-path '*/{file}'")), "{file}");
    }
    for dir in microbox::LOGIN_STATE_DIRS {
        assert!(script.contains(&format!("-path '*/{dir}/*'")), "{dir}");
    }
    for (config, markers) in microbox::ACCOUNT_CONFIGS {
        assert!(script.contains(&format!("-name '{config}'")), "{config}");
        for marker in *markers {
            assert!(script.contains(&format!("-e '{marker}'")), "{marker}");
        }
    }
    for pruned in ["/proc", "/sys", "/dev", "/.msb"] {
        assert!(script.contains(&format!("-path {pruned} ")), "{pruned}");
    }
    assert!(!script.contains("entrypoint"));
}

#[test]
fn the_scan_output_is_read_as_one_path_per_line_and_printable_only() {
    let out = b"/root/.claude/.credentials.json\n\n/home/agent/.netrc\n/x/evil\x1b[2Jname\n";
    assert_eq!(
        parse_login_state(out),
        [
            "/root/.claude/.credentials.json",
            "/home/agent/.netrc",
            "/x/evil?[2Jname"
        ]
    );
}

#[test]
fn a_host_without_box_homes_has_no_leftovers() {
    let boxes = std::env::temp_dir().join(format!("microbox-guest-none-{}", std::process::id()));
    assert!(abandoned_boxes(&boxes).unwrap().is_empty());
}

#[test]
fn the_profile_of_toolchains_sets_what_a_bundle_says_it_needs() {
    // A bundle can say in `etc/microbox-env.sh` what its programs need to be found, as the
    // Chromium bundle does for Playwright (ADR-0013). A bundle without the file adds nothing.
    let root = std::env::temp_dir().join(format!("microbox-guest-env-{}", std::process::id()));
    for directory in ["with/1/bin", "with/1/etc", "without/2/bin"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    std::fs::write(
        root.join("with/1/etc/microbox-env.sh"),
        "export FROM_THE_BUNDLE='set by it'\n",
    )
    .unwrap();
    let python = Toolchain::new("python", "3.13.18").unwrap();
    let copy = copy_in_command(CopyIn::Toolchain(&python));
    let (_, profile) = copy.args[1].split_once("<<'EOF'\n").unwrap();
    let (profile, _) = profile.split_once("\nEOF\n").unwrap();
    let profile = profile.replace("/opt/microbox/toolchains", root.to_str().unwrap());

    let out = std::process::Command::new("/bin/sh")
        .args(["-euc", &format!("{profile}\nenv")])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();

    std::fs::remove_dir_all(&root).unwrap();
    assert!(out.status.success(), "{out:?}");
    let env = String::from_utf8(out.stdout).unwrap();
    assert!(env.contains("FROM_THE_BUNDLE=set by it\n"), "{env}");
    assert!(env.contains("/with/1/bin:"), "{env}");
    assert!(env.contains("/without/2/bin:"), "{env}");
}
