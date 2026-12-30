//! L1: `microbox key` as a user runs it, with the real binary, a pseudo terminal and a stand-in
//! for `secret-tool`. Proves too that a value is asked for on the controlling terminal, not on
//! stdin, and that the terminal is given back after Ctrl-C (INV-22). Only obvious dummies.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)]
#[path = "../../microbox/tests/support/pty.rs"]
mod pty;
#[allow(dead_code)]
#[path = "../../microbox/tests/support/secret_tool.rs"]
mod secret_tool;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use pty::Pty;
use secret_tool::FakeSecretTool;

const DUMMY: &str = "dummy-secret-0000";
const KEY: &str = "ANTHROPIC_API_KEY";
const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// Begins like the token of `claude setup-token`.
const DUMMY_TOKEN: &str = "sk-ant-oat01-dummy-secret-0000";

/// As in `microbox/tests/support/mod.rs`: this process never holds the file open for writing.
fn write_executable(path: &Path, contents: &str) {
    let status = Command::new("sh")
        .args(["-c", "printf %s \"$2\" > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .arg(contents)
        .status()
        .unwrap();
    assert!(status.success());
}

struct Dir(PathBuf);

impl Dir {
    fn new(label: &str) -> Self {
        let name = format!("microbox-key-{label}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `program` with `args`, the stand-in for `secret-tool` first on `PATH` and no `CI`.
fn command(dir: &Path, program: &str, args: &[&str]) -> Command {
    let path = std::env::var("PATH").unwrap();
    let mut command = Command::new(program);
    command
        .args(args)
        .env("PATH", format!("{}:{path}", dir.join("bin").display()))
        .env_remove("CI")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// `microbox <args>` in a session of its own, so without a controlling terminal.
fn without_terminal(dir: &Path, args: &[&str]) -> Command {
    let mut all = vec!["--wait", env!("CARGO_BIN_EXE_microbox")];
    all.extend(args);
    command(dir, "setsid", &all)
}

/// Runs `microbox <args>` with `pty` as its controlling terminal and nothing on stdin, while a
/// user answers the question with `keys`.
fn on_terminal(dir: &Path, pty: &Pty, args: &[&str], keys: &str) -> Output {
    let before = pty.settings();
    // `setsid --ctty` makes its stdin the controlling terminal; microbox then gets another stdin.
    let shell = ["sh", "-c", "exec \"$@\" < /dev/null", "sh"];
    let mut all = vec!["--ctty", "--wait"];
    all.extend(shell);
    all.push(env!("CARGO_BIN_EXE_microbox"));
    all.extend(args);
    let child = command(dir, "setsid", &all)
        .stdin(pty.stdin())
        .spawn()
        .unwrap();
    pty.answer(KEY, keys);
    let output = child.wait_with_output().unwrap();
    assert_eq!(pty.settings(), before, "the terminal is not as before");
    output
}

/// Everything the process said, checked for the value.
fn said(output: &Output) -> String {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text.contains("dummy-secret"), "{text}");
    text
}

#[test]
fn a_key_is_asked_for_on_the_terminal_stored_and_removed() {
    let dir = Dir::new("store");
    let tool = FakeSecretTool::new(&dir.0);
    let pty = Pty::new();

    let stored = on_terminal(&dir.0, &pty, &["key", "store", KEY], &format!("{DUMMY}\r"));
    let text = said(&stored);
    assert_eq!(stored.status.code(), Some(0), "{text}");
    assert_eq!(tool.stored(KEY).as_deref(), Some(DUMMY));
    assert!(!pty.screen().contains(DUMMY), "{}", pty.screen());
    // The user learns how a run gets it.
    assert!(
        text.contains("--secret-source ANTHROPIC_API_KEY=keyring"),
        "{text}"
    );

    let removed = without_terminal(&dir.0, &["key", "remove", KEY, "--json"])
        .output()
        .unwrap();
    assert_eq!(removed.status.code(), Some(0), "{}", said(&removed));
    assert_eq!(
        String::from_utf8(removed.stdout).unwrap(),
        "{\"schema_version\":1,\"name\":\"ANTHROPIC_API_KEY\",\"result\":\"removed\"}\n"
    );
    assert_eq!(tool.stored(KEY), None);
    assert!(!tool.arguments().contains(DUMMY));
}

#[test]
fn ctrl_c_stores_nothing_and_gives_the_terminal_back() {
    let dir = Dir::new("ctrl-c");
    let tool = FakeSecretTool::new(&dir.0);
    let pty = Pty::new();

    let output = on_terminal(&dir.0, &pty, &["key", "store", KEY], "dummy-sec\x03");

    let text = said(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("interrupted"), "{text}");
    assert_eq!(tool.arguments(), "");
    assert!(pty.echoes());
}

#[test]
fn without_a_question_the_key_comes_from_stdin() {
    let dir = Dir::new("stdin");
    let tool = FakeSecretTool::new(&dir.0);
    let store = |value: &str| {
        let mut child = without_terminal(&dir.0, &["key", "store", KEY, "--stdin", "--json"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // One that is too long is not read to its end.
        let _ = stdin.write_all(value.as_bytes());
        drop(stdin);
        child.wait_with_output().unwrap()
    };

    let output = store(&format!("{DUMMY}\n"));
    assert_eq!(output.status.code(), Some(0), "{}", said(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["result"], "stored");
    assert_eq!(tool.stored(KEY).as_deref(), Some(DUMMY));

    for bad in [
        "",
        "\n",
        "dummy-secret-1111\nsecond line",
        &"x".repeat(70_000),
    ] {
        let output = store(bad);
        assert_eq!(output.status.code(), Some(2), "{}", said(&output));
        let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(error["status"], "usage");
        assert_eq!(tool.stored(KEY).as_deref(), Some(DUMMY));
    }
}

/// Anthropic does not allow other programs to store the token of a Claude subscription: microbox
/// takes it neither under its name nor by its look under another one.
#[test]
fn the_token_of_a_claude_subscription_is_refused_and_not_stored() {
    let dir = Dir::new("subscription");
    let tool = FakeSecretTool::new(&dir.0);
    tool.put(KEY, "dummy-secret-1111");
    let refused = |output: &Output| {
        let text = said(output);
        assert_eq!(output.status.code(), Some(2), "{text}");
        assert!(!text.contains("sk-ant-oat"), "{text}");
        // The user learns how a run gets it instead.
        assert!(
            text.contains("--secret-source CLAUDE_CODE_OAUTH_TOKEN=prompt"),
            "{text}"
        );
    };

    // By its name, before anybody is asked for a value. A question would wait for ever.
    let pty = Pty::new();
    let mut args = vec!["--ctty", "--wait", "timeout", "--foreground", "20"];
    args.push(env!("CARGO_BIN_EXE_microbox"));
    args.extend(["key", "store", TOKEN]);
    let by_name = command(&dir.0, "setsid", &args)
        .stdin(pty.stdin())
        .output()
        .unwrap();
    refused(&by_name);
    assert_eq!(pty.screen(), "");

    // By its look, as typed and as a script gives it.
    let typed = format!("{DUMMY_TOKEN}\r");
    refused(&on_terminal(&dir.0, &pty, &["key", "store", KEY], &typed));
    for (name, value) in [
        (TOKEN, DUMMY),
        (KEY, DUMMY_TOKEN),
        ("OTHER_TOKEN", &format!(" {DUMMY_TOKEN}\n")),
        (KEY, &format!("Bearer {DUMMY_TOKEN}")),
    ] {
        let mut child = without_terminal(&dir.0, &["key", "store", name, "--stdin", "--json"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        // One that is refused by its name is not read.
        let _ = child.stdin.take().unwrap().write_all(value.as_bytes());
        let output = child.wait_with_output().unwrap();
        refused(&output);
        let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(error["status"], "usage");
    }

    assert_eq!(tool.arguments(), "", "secret-tool was started");
    assert_eq!(tool.stored(KEY).as_deref(), Some("dummy-secret-1111"));
}

#[test]
fn a_token_that_is_already_there_can_be_removed() {
    let dir = Dir::new("subscription-remove");
    let tool = FakeSecretTool::new(&dir.0);
    tool.put(TOKEN, DUMMY_TOKEN);

    let output = without_terminal(&dir.0, &["key", "remove", TOKEN])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0), "{}", said(&output));
    assert_eq!(tool.stored(TOKEN), None);
}

#[test]
fn nobody_is_asked_without_a_terminal_with_json_or_in_ci() {
    let dir = Dir::new("no-question");
    let tool = FakeSecretTool::new(&dir.0);
    let pty = Pty::new();

    let no_terminal = without_terminal(&dir.0, &["key", "store", KEY])
        .output()
        .unwrap();
    let on_the_terminal = |args: &[&str], ci: bool| {
        let mut all = vec!["--ctty", "--wait", env!("CARGO_BIN_EXE_microbox")];
        all.extend(args);
        let mut command = command(&dir.0, "setsid", &all);
        if ci {
            command.env("CI", "");
        }
        command.stdin(pty.stdin()).output().unwrap()
    };
    let json = on_the_terminal(&["key", "store", KEY, "--json"], false);
    let ci = on_the_terminal(&["key", "store", KEY], true);
    // What is typed there would be shown.
    let typed = on_the_terminal(&["key", "store", KEY, "--stdin"], false);

    for output in [no_terminal, json, ci, typed] {
        let text = said(&output);
        assert_eq!(output.status.code(), Some(2), "{text}");
        assert!(text.contains("--stdin"), "{text}");
    }
    assert_eq!(pty.screen(), "");
    assert_eq!(tool.arguments(), "");
}

#[test]
fn a_failing_credential_store_is_an_internal_error_with_a_way_out() {
    let dir = Dir::new("no-bus");
    let tool = FakeSecretTool::new(&dir.0);
    tool.set("no-bus");

    let output = without_terminal(&dir.0, &["key", "remove", KEY, "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1), "{}", said(&output));
    let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(error["error"].as_str().unwrap().contains("WSL2"), "{error}");

    // Whoever stores a key wants it for a run, and that works without a store.
    let output = on_terminal(
        &dir.0,
        &Pty::new(),
        &["key", "store", KEY],
        "dummy-secret-0000\n",
    );
    let text = said(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("`microbox claude` asks for its key in each run"),
        "{text}"
    );
    assert!(
        text.contains(&format!("--secret-source {KEY}=prompt")),
        "{text}"
    );
}

#[test]
fn a_key_among_the_arguments_is_refused_and_not_repeated() {
    let dir = Dir::new("argument");
    let tool = FakeSecretTool::new(&dir.0);
    for args in [
        &["key"][..],
        &["key", DUMMY],
        &["key", "store"],
        &["key", "store", DUMMY],
        &["key", "store", KEY, DUMMY],
        &["key", "store", KEY, "--dummy-secret-0000"],
        &["key", "remove", KEY, DUMMY],
        &["key", "remove", KEY, "--stdin"],
        &["key", "store", KEY, DUMMY, "--json"],
    ] {
        let output = without_terminal(&dir.0, args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}: {}", said(&output));
    }
    assert_eq!(tool.arguments(), "");
}
