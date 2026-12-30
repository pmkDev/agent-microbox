//! L1: `microbox demo` as a process: arguments, `--json`, and that it needs nothing of the
//! directory or the git configuration it is started with. L1 hosts have no usable KVM (see
//! `cli.rs`), so the run ends at preflight, after the demo's repository was made. What the demo
//! reports about a box is in `crates/microbox/tests/demo.rs` (fake box) and `binary_l2.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)]
#[path = "../../microbox/tests/support/pty.rs"]
mod pty;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use pty::Pty;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("microbox-demo-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn count(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

/// `microbox demo` in an empty directory that is no repository, with `home` as `HOME`.
fn demo(dir: &Path, home: &Path, extra: &[&str]) -> Output {
    let cwd = dir.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .current_dir(&cwd)
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .arg("demo")
        .arg("--state-dir")
        .arg(dir.join("state"))
        .args(extra)
        .output()
        .unwrap();
    assert_eq!(count(&cwd), 0, "the demo wrote where it was started");
    output
}

#[test]
fn the_git_configuration_of_the_user_has_no_say_in_the_invented_repository() {
    let dir = temp_dir("git-config");
    let home = dir.join("home");
    std::fs::create_dir_all(home.join("template/hooks")).unwrap();
    std::fs::write(home.join("ignored"), "*\n").unwrap();
    let config = format!(
        "[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = false\n[core]\n\tautocrlf = true\n\
         \texcludesFile = {0}/ignored\n\thooksPath = {0}/template/hooks\n\
         [init]\n\ttemplateDir = {0}/template\n",
        home.display()
    );
    std::fs::write(home.join(".gitconfig"), config).unwrap();

    let output = demo(&dir, &home, &["--json"]);

    // Preflight comes after the repository: a commit that failed would be another error.
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["status"], "preflight_failed", "{report}");
    assert_eq!(report["exit_code"], 3);
    assert_eq!(report["attempts"], serde_json::json!([]));
    assert_eq!(count(&dir.join("state/demo")), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_json_it_says_on_stdout_why_it_shows_nothing() {
    let dir = temp_dir("human");

    let output = demo(&dir, &dir, &[]);

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("shows nothing about the box"), "{stdout}");
    assert!(stdout.contains("KVM"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Like every command: what does not fit into the terminal goes on behind the mark.
#[test]
fn on_a_terminal_every_line_fits_and_none_goes_on_unmarked() {
    let dir = temp_dir("terminal");
    let pty = Pty::new();
    pty.resize(60);

    let status = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .current_dir(&dir)
        .env("HOME", &dir)
        .args(["demo", "--state-dir"])
        .arg(dir.join("state"))
        .stdin(Stdio::null())
        .stdout(pty.stdin())
        .stderr(pty.stdin())
        .status()
        .unwrap();

    assert_eq!(status.code(), Some(3));
    // The last thing on the screen, so that all before it is there.
    let mut device = std::fs::File::options()
        .write(true)
        .open(&pty.device)
        .unwrap();
    device.write_all(b"END").unwrap();
    pty.wait_for("END");
    let screen = pty.screen().replace("\r\n", "\n");
    assert!(
        screen.starts_with("microbox: starting a box for the demo."),
        "{screen}"
    );
    assert!(screen.contains("\n  | "), "{screen}");
    for line in screen.lines() {
        assert!(line.chars().count() <= 60, "{line:?} in {screen}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_option_is_a_usage_error_and_the_help_names_the_command() {
    let dir = temp_dir("usage");

    let output = demo(&dir, &dir, &["--profile"]);

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let help = Command::new(env!("CARGO_BIN_EXE_microbox"))
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("microbox demo"), "{help}");
    let _ = std::fs::remove_dir_all(&dir);
}
