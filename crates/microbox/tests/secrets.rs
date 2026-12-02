//! L1: secret providers, placeholders and the redactor (INV-20 L1 part, INV-22, ADR-0006),
//! through `SecretProviders::load` and `Redactor`. The `keepassxc` provider runs against a fake
//! `keepassxc-cli` script. Only obvious dummies appear here (`dummy-secret-0000`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::{Path, PathBuf};

use microbox::{
    EffectivePolicy, HostEnv, Keepassxc, KeepassxcUnlock, ProjectPolicy, Redactor, SecretEntry,
    SecretProviders, SecretSource, SecretValue,
};
use support::TempDir;

const DUMMY: &str = "dummy-secret-0000";
const DUMMY_2: &str = "dummy-secret-1111";

fn entries(text: &str) -> Vec<SecretEntry> {
    let project = ProjectPolicy::from_toml(text).unwrap();
    EffectivePolicy::build(&[], Some(&project))
        .unwrap()
        .secrets()
        .to_vec()
}

fn anthropic_token() -> Vec<SecretEntry> {
    EffectivePolicy::build(&["llm-anthropic".to_owned()], None)
        .unwrap()
        .secrets()
        .to_vec()
}

fn env_providers(vars: &[(&str, &str)]) -> SecretProviders {
    SecretProviders {
        env: HostEnv::from_vars(vars.iter().map(|(k, v)| (*k, *v))),
        ..SecretProviders::default()
    }
}

const TWO_KEEPASSXC_SECRETS: &str = r#"
[egress]
allow = [ { host = "api.example.com", reason = "example API" } ]

[secrets.FIRST_TOKEN]
source = "keepassxc:Dev/First"
hosts = ["api.example.com"]
headers = ["Authorization"]
reason = "first"

[secrets.SECOND_TOKEN]
source = "keepassxc:Dev/Second entry"
hosts = ["api.example.com"]
headers = ["X-Api-Key"]
reason = "second"
"#;

/// A fake `keepassxc-cli` speaking the interactive `open` protocol: it reads the database
/// password, then `show -s -a Password "<entry>"` commands until `quit`, printing a prompt before
/// each command. Every invocation (one per unlock) is appended to `invocations`; the environment
/// it was started with goes to `environment`.
fn fake_keepassxc(dir: &TempDir) -> PathBuf {
    let script = dir.path().join("keepassxc-cli");
    let invocations = dir.path().join("invocations");
    let environment = dir.path().join("environment");
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
echo "$*" >> '{invocations}'
export -p > '{environment}'
read -r password
if [ "$password" != "dummy-database-password" ]; then
  echo "Error while reading the database: Invalid credentials were provided" >&2
  exit 1
fi
while printf 'db> '; read -r line; do
  case "$line" in
    'show -s -a Password "Dev/First"') echo '{DUMMY}' ;;
    'show -s -a Password "Dev/Second entry"') echo '{DUMMY_2}' ;;
    quit) exit 0 ;;
    *) echo "Could not find entry" >&2 ;;
  esac
done
"#,
            invocations = invocations.display(),
            environment = environment.display(),
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn keepassxc(program: &Path, password: &str) -> Keepassxc {
    Keepassxc {
        program: program.to_path_buf(),
        database: PathBuf::from("/nonexistent/db.kdbx"),
        unlock: KeepassxcUnlock::Password(SecretValue::new(password)),
    }
}

fn read_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

// ---- env provider ---------------------------------------------------------------------------

#[test]
fn the_env_provider_reads_the_value_and_removes_it_from_the_cli_environment() {
    let mut providers = env_providers(&[("CLAUDE_CODE_OAUTH_TOKEN", DUMMY), ("HOME", "/home/u")]);

    let bindings = providers.load(&anthropic_token()).unwrap();

    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].name, "CLAUDE_CODE_OAUTH_TOKEN");
    assert_eq!(bindings[0].value.expose(), DUMMY);
    let hosts: Vec<&str> = bindings[0].hosts.iter().map(|h| h.as_str()).collect();
    assert_eq!(hosts, ["api.anthropic.com"]);
    assert_eq!(bindings[0].headers, ["Authorization"]);
    assert_eq!(providers.env.get("CLAUDE_CODE_OAUTH_TOKEN"), None);
    assert_eq!(providers.env.get("HOME"), Some("/home/u"));
}

#[test]
fn the_env_provider_reads_an_explicitly_named_variable() {
    let mut providers = env_providers(&[("CI_EXAMPLE", DUMMY)]);
    let entries = entries(
        r#"
        [egress]
        allow = [ { host = "api.example.com", reason = "example API" } ]
        [secrets.EXAMPLE_TOKEN]
        source = "env:CI_EXAMPLE"
        hosts = ["api.example.com"]
        headers = ["Authorization"]
        reason = "example"
        "#,
    );

    let bindings = providers.load(&entries).unwrap();

    assert_eq!(bindings[0].name, "EXAMPLE_TOKEN");
    assert_eq!(bindings[0].value.expose(), DUMMY);
    assert_eq!(providers.env.get("CI_EXAMPLE"), None);
}

#[test]
fn a_missing_variable_fails_naming_the_secret_and_the_variable() {
    let mut providers = env_providers(&[]);

    let err = providers.load(&anthropic_token()).unwrap_err().to_string();

    assert!(err.contains("CLAUDE_CODE_OAUTH_TOKEN"), "{err}");
    assert!(err.contains("environment"), "{err}");
}

#[test]
fn empty_short_or_multi_line_values_are_rejected_without_echoing_them() {
    for value in ["", "tiny1", "dummy-secret-0000\nsecond-line"] {
        let mut providers = env_providers(&[("CLAUDE_CODE_OAUTH_TOKEN", value)]);
        let err = providers.load(&anthropic_token()).unwrap_err().to_string();
        assert!(err.contains("CLAUDE_CODE_OAUTH_TOKEN"), "{err}");
        if !value.is_empty() {
            assert!(!err.contains(value), "{err}");
        }
    }
}

#[test]
fn a_source_override_changes_where_a_profile_secret_is_read_from() {
    let mut providers = env_providers(&[("LOCAL_TOKEN", DUMMY)]);
    providers.source_overrides.insert(
        "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
        SecretSource::Env {
            var: "LOCAL_TOKEN".to_owned(),
        },
    );

    let bindings = providers.load(&anthropic_token()).unwrap();

    assert_eq!(bindings[0].value.expose(), DUMMY);
}

#[test]
fn an_override_for_a_secret_the_policy_does_not_have_is_rejected() {
    let mut providers = env_providers(&[("LOCAL_TOKEN", DUMMY)]);
    providers.source_overrides.insert(
        "UNKNOWN_TOKEN".to_owned(),
        SecretSource::Env {
            var: "LOCAL_TOKEN".to_owned(),
        },
    );

    let err = providers.load(&anthropic_token()).unwrap_err().to_string();

    assert!(err.contains("UNKNOWN_TOKEN"), "{err}");
}

// ---- placeholders (INV-20, L1 part) ---------------------------------------------------------

#[test]
fn the_guest_facing_environment_holds_placeholders_only() {
    let mut providers = env_providers(&[("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)]);
    let bindings = providers.load(&anthropic_token()).unwrap();

    let placeholder = &bindings[0].placeholder;
    assert!(!placeholder.contains(DUMMY), "{placeholder}");
    assert!(
        placeholder.starts_with("microbox-placeholder-"),
        "{placeholder}"
    );
    assert_eq!(
        microbox::guest_env(&bindings),
        vec![("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), placeholder.clone())]
    );
}

#[test]
fn placeholders_differ_between_loads() {
    let load = || {
        env_providers(&[("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)])
            .load(&anthropic_token())
            .unwrap()[0]
            .placeholder
            .clone()
    };
    assert_ne!(load(), load());
}

// ---- keepassxc provider ---------------------------------------------------------------------

#[test]
fn the_keepassxc_provider_reads_all_entries_in_one_unlock() {
    let dir = TempDir::new("kpxc-one-unlock");
    let program = fake_keepassxc(&dir);
    let mut providers = SecretProviders {
        keepassxc: Some(keepassxc(&program, "dummy-database-password")),
        ..SecretProviders::default()
    };

    let bindings = providers.load(&entries(TWO_KEEPASSXC_SECRETS)).unwrap();

    let values: Vec<(&str, &str)> = bindings
        .iter()
        .map(|b| (b.name.as_str(), b.value.expose()))
        .collect();
    assert_eq!(values, [("FIRST_TOKEN", DUMMY), ("SECOND_TOKEN", DUMMY_2)]);
    assert_eq!(
        read_lines(&dir.path().join("invocations")),
        ["open -q /nonexistent/db.kdbx"]
    );
}

#[test]
fn keepassxc_cli_does_not_inherit_secrets_taken_from_the_environment() {
    let dir = TempDir::new("kpxc-env");
    let program = fake_keepassxc(&dir);
    let mut providers = SecretProviders {
        env: HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", DUMMY), ("LANG", "C.UTF-8")]),
        keepassxc: Some(keepassxc(&program, "dummy-database-password")),
        ..SecretProviders::default()
    };
    let mut all = anthropic_token();
    let mut project = entries(TWO_KEEPASSXC_SECRETS);
    // Bind the keepassxc secrets to the anthropic host so both sets fit one policy.
    for entry in &mut project {
        entry.hosts = all[0].hosts.clone();
    }
    all.extend(project);

    let bindings = providers.load(&all).unwrap();

    assert_eq!(bindings.len(), 3);
    let environment = std::fs::read_to_string(dir.path().join("environment")).unwrap();
    assert!(environment.contains("LANG"), "{environment}");
    assert!(!environment.contains(DUMMY), "{environment}");
    assert!(
        !environment.contains("CLAUDE_CODE_OAUTH_TOKEN"),
        "{environment}"
    );
}

#[test]
fn keepassxc_is_not_started_when_no_secret_references_it() {
    let dir = TempDir::new("kpxc-unused");
    let program = fake_keepassxc(&dir);
    let mut providers = SecretProviders {
        env: HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)]),
        keepassxc: Some(keepassxc(&program, "dummy-database-password")),
        ..SecretProviders::default()
    };

    providers.load(&anthropic_token()).unwrap();

    assert!(read_lines(&dir.path().join("invocations")).is_empty());
}

#[test]
fn a_wrong_database_password_fails_without_echoing_it() {
    let dir = TempDir::new("kpxc-wrong");
    let program = fake_keepassxc(&dir);
    let mut providers = SecretProviders {
        keepassxc: Some(keepassxc(&program, "wrong-password-0000")),
        ..SecretProviders::default()
    };

    let err = providers
        .load(&entries(TWO_KEEPASSXC_SECRETS))
        .unwrap_err()
        .to_string();

    assert!(err.contains("keepassxc"), "{err}");
    assert!(err.contains("Invalid credentials"), "{err}");
    assert!(!err.contains("wrong-password-0000"), "{err}");
}

#[test]
fn a_missing_entry_fails_the_load() {
    let dir = TempDir::new("kpxc-missing");
    let program = fake_keepassxc(&dir);
    let mut providers = SecretProviders {
        keepassxc: Some(keepassxc(&program, "dummy-database-password")),
        ..SecretProviders::default()
    };
    let text = TWO_KEEPASSXC_SECRETS.replace("Dev/Second entry", "Dev/Missing");

    let err = providers.load(&entries(&text)).unwrap_err().to_string();

    assert!(err.contains("Could not find entry"), "{err}");
    assert!(!err.contains(DUMMY), "{err}");
}

#[test]
fn a_keepassxc_reference_without_a_database_is_rejected() {
    let mut providers = SecretProviders::default();

    let err = providers
        .load(&entries(TWO_KEEPASSXC_SECRETS))
        .unwrap_err()
        .to_string();

    assert!(err.contains("database"), "{err}");
}

#[test]
fn a_keepassxc_cli_that_cannot_be_started_fails_the_load() {
    let mut providers = SecretProviders {
        keepassxc: Some(keepassxc(
            Path::new("/nonexistent/keepassxc-cli"),
            "dummy-database-password",
        )),
        ..SecretProviders::default()
    };

    let err = providers
        .load(&entries(TWO_KEEPASSXC_SECRETS))
        .unwrap_err()
        .to_string();

    assert!(err.contains("keepassxc-cli"), "{err}");
}

// ---- Debug output ---------------------------------------------------------------------------

#[test]
fn no_type_holding_a_secret_prints_it_in_debug_output() {
    let value = SecretValue::new(DUMMY);
    let env = HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", DUMMY)]);
    let mut providers = SecretProviders {
        env: env.clone(),
        keepassxc: Some(keepassxc(Path::new("keepassxc-cli"), DUMMY_2)),
        ..SecretProviders::default()
    };
    let debug_providers = format!("{providers:?}");
    let bindings = providers.load(&anthropic_token()).unwrap();
    let redactor = Redactor::new(&bindings);

    for debug in [
        format!("{value:?}"),
        format!("{env:?}"),
        debug_providers,
        format!("{bindings:?}"),
        format!("{redactor:?}"),
    ] {
        assert!(!debug.contains(DUMMY), "{debug}");
        assert!(!debug.contains(DUMMY_2), "{debug}");
    }
    assert!(format!("{env:?}").contains("CLAUDE_CODE_OAUTH_TOKEN"));
}

// ---- redactor (INV-22) ----------------------------------------------------------------------

fn redactor(values: &[(&str, &str)]) -> Redactor {
    let vars: Vec<(&str, &str)> = values.to_vec();
    let mut providers = env_providers(&vars);
    let entries: Vec<SecretEntry> = values
        .iter()
        .map(|(name, _)| {
            let mut entry = anthropic_token().remove(0);
            entry.name = (*name).to_owned();
            entry.source = SecretSource::Env {
                var: (*name).to_owned(),
            };
            entry
        })
        .collect();
    Redactor::new(&providers.load(&entries).unwrap())
}

#[test]
fn the_redactor_replaces_every_loaded_value_with_the_secret_name() {
    let redactor = redactor(&[("FIRST_TOKEN", DUMMY), ("SECOND_TOKEN", DUMMY_2)]);

    let text = format!("a {DUMMY} b {DUMMY_2} c {DUMMY}");

    assert_eq!(
        redactor.redact(&text),
        "a [redacted:FIRST_TOKEN] b [redacted:SECOND_TOKEN] c [redacted:FIRST_TOKEN]"
    );
}

#[test]
fn the_redactor_catches_json_escaped_values() {
    let tricky = "dummy\"secret\\0000";
    let redactor = redactor(&[("TRICKY_TOKEN", tricky)]);
    let json =
        serde_json::to_string(&serde_json::json!({ "error": format!("x {tricky} y") })).unwrap();

    let redacted = redactor.redact(&json);

    assert!(!redacted.contains("0000"), "{redacted}");
    assert!(redacted.contains("[redacted:TRICKY_TOKEN]"), "{redacted}");
    serde_json::from_str::<serde_json::Value>(&redacted).unwrap();
}

#[test]
fn the_redactor_prefers_the_longest_value_when_values_overlap() {
    let redactor = redactor(&[
        ("SHORT_TOKEN", "dummy-secret"),
        ("LONG_TOKEN", "dummy-secret-0000"),
    ]);

    assert_eq!(
        redactor.redact("dummy-secret-0000 and dummy-secret"),
        "[redacted:LONG_TOKEN] and [redacted:SHORT_TOKEN]"
    );
}

#[test]
fn an_empty_redactor_leaves_text_alone() {
    assert_eq!(
        Redactor::default().redact("nothing to hide"),
        "nothing to hide"
    );
}
