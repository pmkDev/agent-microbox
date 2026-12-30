//! L1: the `keyring` provider and what `microbox key` does with the credential store (INV-20,
//! INV-22, ADR-0006), against a stand-in for `secret-tool` that behaves as the real one was seen
//! to. Only obvious dummies appear here (`dummy-secret-0000`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use microbox::{
    EffectivePolicy, HostEnv, Keyring, SecretEntry, SecretName, SecretProviders, SecretSource,
    SecretValue,
};
use support::TempDir;
use support::secret_tool::FakeSecretTool;

const DUMMY: &str = "dummy-secret-0000";
const KEY: &str = "ANTHROPIC_API_KEY";
const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";

fn api_key() -> Vec<SecretEntry> {
    EffectivePolicy::build(&["llm-anthropic-key".to_owned()], None)
        .unwrap()
        .secrets()
        .to_vec()
}

/// Reads the API key of the profile from the credential store instead of the environment.
fn providers(tool: &FakeSecretTool, env: HostEnv) -> SecretProviders {
    SecretProviders {
        env,
        keyring: Keyring::with_program(tool.program()),
        source_overrides: [(KEY.to_owned(), SecretSource::Keyring)].into(),
        ..SecretProviders::default()
    }
}

fn load_error(tool: &FakeSecretTool) -> String {
    providers(tool, host_env())
        .load(&api_key())
        .unwrap_err()
        .to_string()
}

fn host_env() -> HostEnv {
    HostEnv::from_vars([("PATH", std::env::var("PATH").unwrap())])
}

fn name(name: &str) -> SecretName {
    SecretName::parse(name).unwrap()
}

#[test]
fn a_run_reads_the_key_from_the_credential_store_and_the_guest_sees_a_placeholder() {
    let dir = TempDir::new("keyring-read");
    let tool = FakeSecretTool::new(dir.path());
    tool.put(KEY, DUMMY);

    let bindings = providers(&tool, host_env()).load(&api_key()).unwrap();

    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].value.expose(), DUMMY);
    assert_eq!(bindings[0].headers, ["x-api-key"]);
    let guest = microbox::guest_env(&bindings);
    assert_eq!(guest[0].0, KEY);
    assert!(guest[0].1.starts_with("microbox-placeholder-"), "{guest:?}");
    assert!(!format!("{bindings:?}").contains(DUMMY));
}

#[test]
fn a_stored_key_is_read_back_and_removed_again() {
    let dir = TempDir::new("keyring-roundtrip");
    let tool = FakeSecretTool::new(dir.path());
    let keyring = Keyring::with_program(tool.program());

    keyring
        .store(&host_env(), &name(KEY), SecretValue::new(DUMMY))
        .unwrap();
    assert_eq!(tool.stored(KEY).as_deref(), Some(DUMMY));
    let bindings = providers(&tool, host_env()).load(&api_key()).unwrap();
    assert_eq!(bindings[0].value.expose(), DUMMY);

    keyring.remove(&host_env(), &name(KEY)).unwrap();
    assert_eq!(tool.stored(KEY), None);
    // `secret-tool` says nothing when there is nothing to remove, or when the store is locked.
    // Then microbox must not claim that the key is gone.
    let err = keyring
        .remove(&host_env(), &name(KEY))
        .unwrap_err()
        .to_string();
    assert!(err.contains(KEY) && err.contains("locked"), "{err}");
}

#[test]
fn the_value_is_never_an_argument_or_in_the_environment_of_secret_tool() {
    let dir = TempDir::new("keyring-argv");
    let tool = FakeSecretTool::new(dir.path());
    let keyring = Keyring::with_program(tool.program());
    let env = HostEnv::from_vars([
        ("PATH", std::env::var("PATH").unwrap().as_str()),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "dummy-secret-1111"),
    ]);

    keyring
        .store(&env, &name(KEY), SecretValue::new(DUMMY))
        .unwrap();
    providers(&tool, env.clone()).load(&api_key()).unwrap();
    keyring.remove(&env, &name(KEY)).unwrap();

    let arguments = tool.arguments();
    assert_eq!(arguments.lines().count(), 3, "{arguments}");
    assert!(!arguments.contains(DUMMY), "{arguments}");
    let environment = tool.environment();
    assert!(!environment.contains(DUMMY), "{environment}");
    assert!(!environment.contains("dummy-secret-1111"), "{environment}");
    // Without these it does not find the credential store.
    assert!(environment.contains("DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus"));
    assert!(environment.contains("XDG_RUNTIME_DIR=/run/user/1000"));
}

#[test]
fn a_secret_read_from_the_bus_variable_does_not_reach_secret_tool() {
    let dir = TempDir::new("keyring-bus-secret");
    let tool = FakeSecretTool::new(dir.path());
    tool.put(KEY, DUMMY);
    let mut entries = api_key();
    let mut other = entries[0].clone();
    other.name = "OTHER_TOKEN".to_owned();
    other.source = SecretSource::Env {
        var: "DBUS_SESSION_BUS_ADDRESS".to_owned(),
    };
    entries.push(other);
    let env = HostEnv::from_vars([
        ("PATH", std::env::var("PATH").unwrap().as_str()),
        ("DBUS_SESSION_BUS_ADDRESS", "dummy-secret-1111"),
    ]);

    providers(&tool, env).load(&entries).unwrap();

    let environment = tool.environment();
    assert!(!environment.contains("dummy-secret-1111"), "{environment}");
}

#[test]
fn a_line_break_at_the_end_of_a_key_is_dropped() {
    let dir = TempDir::new("keyring-newline");
    let tool = FakeSecretTool::new(dir.path());
    let keyring = Keyring::with_program(tool.program());

    // Stored by `echo <key> | secret-tool store ...`, without microbox.
    tool.put(KEY, &format!("{DUMMY}\n"));
    let bindings = providers(&tool, host_env()).load(&api_key()).unwrap();
    assert_eq!(bindings[0].value.expose(), DUMMY);

    let value = SecretValue::new(format!("{DUMMY}\r\n"));
    keyring.store(&host_env(), &name(KEY), value).unwrap();
    assert_eq!(tool.stored(KEY).as_deref(), Some(DUMMY));
}

#[test]
fn an_empty_or_unusable_key_is_refused_and_the_stored_one_stays() {
    let dir = TempDir::new("keyring-empty");
    let tool = FakeSecretTool::new(dir.path());
    let keyring = Keyring::with_program(tool.program());
    tool.put(KEY, DUMMY);

    for bad in ["", "\n", "short", "dummy-secret-1111\nsecond line"] {
        let err = keyring
            .store(&host_env(), &name(KEY), SecretValue::new(bad))
            .unwrap_err()
            .to_string();
        assert!(err.contains(KEY), "{err}");
        assert!(!err.contains("dummy-secret-1111"), "{err}");
        assert_eq!(tool.stored(KEY).as_deref(), Some(DUMMY));
    }
    tool.put(KEY, "");
    assert!(load_error(&tool).contains("empty"));
}

#[test]
fn a_missing_key_names_the_command_that_stores_one() {
    let dir = TempDir::new("keyring-missing");
    let tool = FakeSecretTool::new(dir.path());

    let err = load_error(&tool);

    assert!(
        err.contains("microbox key store ANTHROPIC_API_KEY"),
        "{err}"
    );
    assert!(err.contains("locked"), "{err}");
}

/// microbox stores no token of a Claude subscription, so it must not name that as the way out.
#[test]
fn a_missing_subscription_token_names_the_prompt_instead() {
    let dir = TempDir::new("keyring-subscription");
    let tool = FakeSecretTool::new(dir.path());
    let token = EffectivePolicy::build(&["llm-anthropic".to_owned()], None).unwrap();
    let mut providers = SecretProviders {
        keyring: Keyring::with_program(tool.program()),
        source_overrides: [(TOKEN.to_owned(), SecretSource::Keyring)].into(),
        ..SecretProviders::default()
    };

    let err = providers.load(token.secrets()).unwrap_err().to_string();

    assert!(!err.contains("key store"), "{err}");
    assert!(
        err.contains("--secret-source CLAUDE_CODE_OAUTH_TOKEN=prompt"),
        "{err}"
    );
}

#[test]
fn the_token_of_a_claude_subscription_is_not_stored() {
    let dir = TempDir::new("keyring-no-token");
    let tool = FakeSecretTool::new(dir.path());
    let keyring = Keyring::with_program(tool.program());

    for (secret, value) in [
        (TOKEN, DUMMY),
        (KEY, "sk-ant-oat01-dummy-secret-0000"),
        (KEY, " sk-ant-oat01-dummy-secret-0000\n"),
        // Other credentials of a login, and one behind an API key.
        (KEY, "sk-ant-ort01-dummy-secret-0000"),
        (KEY, "sk-ant-sid01-dummy-secret-0000"),
        (KEY, "sk-ant-api03-dummy sk-ant-oat01-dummy-secret-0000"),
    ] {
        let err = keyring
            .store(&host_env(), &name(secret), SecretValue::new(value))
            .unwrap_err();
        let text = format!("{err} {err:?}");
        assert!(text.contains("subscription"), "{text}");
        assert!(
            !text.contains("dummy-secret") && !text.contains("sk-ant"),
            "{text}"
        );
    }
    assert_eq!(tool.arguments(), "", "secret-tool was started");

    for key in [
        "sk-ant-api03-dummy-secret-0000",
        "sk-ant-admin01-dummy-secret-0000",
    ] {
        keyring
            .store(&host_env(), &name(KEY), SecretValue::new(key))
            .unwrap();
    }
}

#[test]
fn without_secret_tool_the_error_names_the_package_and_another_way() {
    let mut providers = SecretProviders {
        keyring: Keyring::with_program(Path::new("/nonexistent/secret-tool")),
        source_overrides: [(KEY.to_owned(), SecretSource::Keyring)].into(),
        ..SecretProviders::default()
    };

    let err = providers.load(&api_key()).unwrap_err().to_string();

    assert!(err.contains("libsecret-tools"), "{err}");
    assert!(err.contains("prompt"), "{err}");
}

#[test]
fn without_a_session_bus_the_error_says_so_and_names_another_way() {
    let dir = TempDir::new("keyring-no-bus");
    let tool = FakeSecretTool::new(dir.path());
    tool.set("no-bus");

    let err = load_error(&tool);

    assert!(err.contains("Cannot autolaunch D-Bus"), "{err}");
    assert!(err.contains("WSL2") && err.contains("SSH"), "{err}");
    assert!(err.contains("prompt"), "{err}");
}

#[test]
fn a_locked_store_is_an_error_that_says_what_to_do() {
    let dir = TempDir::new("keyring-locked");
    let tool = FakeSecretTool::new(dir.path());
    tool.put(KEY, DUMMY);
    tool.set("locked");

    assert!(load_error(&tool).contains("unlock"));
    let err = Keyring::with_program(tool.program())
        .store(&host_env(), &name(KEY), SecretValue::new(DUMMY))
        .unwrap_err()
        .to_string();
    assert!(err.contains("locked collection"), "{err}");
    assert!(err.contains("unlock"), "{err}");
}

#[test]
fn a_store_that_never_answers_is_given_up_after_the_time_limit() {
    let dir = TempDir::new("keyring-silent");
    let tool = FakeSecretTool::new(dir.path());
    tool.set("silent");
    let mut providers = providers(&tool, host_env());
    providers.keyring =
        Keyring::with_program(tool.program()).with_timeout(Duration::from_millis(300));

    let started = Instant::now();
    let err = providers.load(&api_key()).unwrap_err().to_string();

    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(err.contains("0.3 s"), "{err}");
    assert!(err.contains("unlock"), "{err}");
}

#[test]
fn an_error_of_secret_tool_never_repeats_the_value() {
    let dir = TempDir::new("keyring-chatty");
    let tool = FakeSecretTool::new(dir.path());
    tool.set("chatty");

    let err = Keyring::with_program(tool.program())
        .store(&host_env(), &name(KEY), SecretValue::new(DUMMY))
        .unwrap_err();

    assert!(err.to_string().contains("refused"), "{err}");
    assert!(!format!("{err} {err:?}").contains(DUMMY), "{err}");
}

#[test]
fn a_name_that_is_no_name_is_refused_without_repeating_it() {
    for typed in [
        "sk-ant-dummy-secret-0000",
        "AKIADUMMYSECRET00000",
        "anthropic",
        "",
        "--label",
    ] {
        let err = SecretName::parse(typed).unwrap_err();
        assert!(typed.is_empty() || !err.contains(typed), "{err}");
    }
}
