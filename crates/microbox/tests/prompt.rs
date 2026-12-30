//! L1: the `prompt` provider asks on a (pseudo) terminal without echo and always gives the
//! terminal back as it was (INV-22, ADR-0006). That it is the controlling terminal and not stdin
//! is proven with the real binary (`microbox-cli/tests/key.rs`). Only obvious dummies are typed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::{
    EffectivePolicy, HostEnv, SecretBinding, SecretEntry, SecretProviders, SecretSource, Terminal,
};
use support::TempDir;
use support::pty::Pty;
use support::secret_tool::FakeSecretTool;

const DUMMY: &str = "dummy-secret-0000";
const KEY: &str = "ANTHROPIC_API_KEY";

fn api_key() -> Vec<SecretEntry> {
    EffectivePolicy::build(&["llm-anthropic-key".to_owned()], None)
        .unwrap()
        .secrets()
        .to_vec()
}

fn providers(terminal: Option<Terminal>) -> SecretProviders {
    SecretProviders {
        terminal,
        source_overrides: [(KEY.to_owned(), SecretSource::Prompt)].into(),
        ..SecretProviders::default()
    }
}

/// Loads the API key while a user types `keys`. Checks what holds in every case: the terminal did
/// not echo while it asked, never showed the value, and is as before.
fn load_while_typing(pty: &Pty, keys: &str) -> Result<Vec<SecretBinding>, String> {
    let before = pty.settings();
    let mut providers = providers(Some(Terminal::at(&pty.device)));
    let result = std::thread::scope(|scope| {
        let load = scope.spawn(|| providers.load(&api_key()).map_err(|e| e.to_string()));
        pty.wait_for(KEY);
        assert!(!pty.echoes());
        pty.answer(KEY, keys);
        load.join().unwrap()
    });
    assert_eq!(pty.settings(), before, "the terminal is not as before");
    assert!(pty.echoes());
    assert!(!pty.screen().contains("dummy"), "{}", pty.screen());
    if let Err(error) = &result {
        assert!(!error.contains("dummy"), "{error}");
    }
    result
}

#[test]
fn the_typed_key_is_loaded_and_never_shown() {
    let pty = Pty::new();

    let bindings = load_while_typing(&pty, &format!("{DUMMY}\r")).unwrap();

    assert_eq!(bindings[0].value.expose(), DUMMY);
    let guest = microbox::guest_env(&bindings);
    assert!(guest[0].1.starts_with("microbox-placeholder-"), "{guest:?}");
    // The user sees what the key is for.
    assert!(pty.screen().contains("api.anthropic.com"));
}

#[test]
fn typing_mistakes_can_be_corrected() {
    let pty = Pty::new();

    let keys = "dummy-wrong\x15dummy-secret-000\u{e9}\x7f0\n";
    let bindings = load_while_typing(&pty, keys).unwrap();

    assert_eq!(bindings[0].value.expose(), DUMMY);
}

#[test]
fn ctrl_c_ends_the_question_and_gives_the_terminal_back() {
    let pty = Pty::new();

    let error = load_while_typing(&pty, "dummy-sec\x03").unwrap_err();

    assert!(error.contains("interrupted"), "{error}");
}

#[test]
fn an_empty_or_unusable_answer_is_an_error() {
    for keys in ["\r", "\x04", "dummy\r", "dummy\x1b[A-secret-0000\r"] {
        let pty = Pty::new();
        let error = load_while_typing(&pty, keys).unwrap_err();
        assert!(error.contains(KEY), "{error}");
    }
}

#[test]
fn what_is_typed_after_the_key_does_not_reach_the_shell() {
    use std::io::Read;

    use rustix::fs::{Mode, OFlags};

    let pty = Pty::new();
    load_while_typing(&pty, &format!("{DUMMY}\rdummy-second-line\r")).unwrap();

    // What the shell would read next.
    let flags = OFlags::RDONLY | OFlags::NOCTTY | OFlags::NONBLOCK;
    let shell = rustix::fs::open(&pty.device, flags, Mode::empty()).unwrap();
    let mut left = [0; 64];
    let read = std::fs::File::from(shell).read(&mut left);
    assert_eq!(read.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn a_device_that_is_no_terminal_is_a_clear_error() {
    let dir = TempDir::new("prompt-no-terminal");
    let file = dir.path().join("file");
    std::fs::write(&file, "dummy-secret-0000\n").unwrap();
    for device in [file, dir.path().join("missing")] {
        let error = providers(Some(Terminal::at(device)))
            .load(&api_key())
            .unwrap_err()
            .to_string();
        assert!(error.contains("no terminal"), "{error}");
        assert!(error.contains("--secret-source"), "{error}");
    }
}

#[test]
fn a_run_that_asks_nobody_refuses_the_source_and_names_the_option() {
    let error = providers(None).load(&api_key()).unwrap_err().to_string();

    assert!(error.contains("--json"), "{error}");
    assert!(
        error.contains("--secret-source ANTHROPIC_API_KEY=keyring"),
        "{error}"
    );
}

/// The credential store takes no token of a Claude subscription, so it is no way out for one.
#[test]
fn a_run_that_asks_nobody_does_not_send_a_subscription_token_to_the_credential_store() {
    const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
    let token = EffectivePolicy::build(&["llm-anthropic".to_owned()], None).unwrap();
    let mut providers = SecretProviders {
        source_overrides: [(TOKEN.to_owned(), SecretSource::Prompt)].into(),
        ..SecretProviders::default()
    };

    let error = providers.load(token.secrets()).unwrap_err().to_string();

    assert!(!error.contains("keyring"), "{error}");
    assert!(
        error.contains("--secret-source CLAUDE_CODE_OAUTH_TOKEN=env"),
        "{error}"
    );
}

#[test]
fn the_user_is_not_asked_when_another_secret_is_missing() {
    let dir = TempDir::new("prompt-last");
    let tool = FakeSecretTool::new(dir.path());
    let pty = Pty::new();
    let mut entries = api_key();
    let mut other = entries[0].clone();
    other.name = "STORED_TOKEN".to_owned();
    other.source = SecretSource::Keyring;
    entries.push(other);
    let mut providers = SecretProviders {
        env: HostEnv::from_vars([("PATH", std::env::var("PATH").unwrap())]),
        keyring: microbox::Keyring::with_program(tool.program()),
        ..providers(Some(Terminal::at(&pty.device)))
    };

    let error = providers.load(&entries).unwrap_err().to_string();

    assert!(error.contains("STORED_TOKEN"), "{error}");
    assert_eq!(pty.screen(), "");
}
