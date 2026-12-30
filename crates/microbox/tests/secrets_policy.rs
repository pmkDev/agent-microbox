//! L1: secret entries in profiles and project policies (INV-21, ADR-0006). Config holds secret
//! references, never values; token-shaped strings are rejected at load time.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::{EffectivePolicy, PolicyError, Profile, ProjectPolicy, SecretSource};

fn llm_anthropic() -> EffectivePolicy {
    EffectivePolicy::build(&["llm-anthropic".to_owned()], None).unwrap()
}

fn project(text: &str) -> Result<ProjectPolicy, PolicyError> {
    ProjectPolicy::from_toml(text)
}

fn rejected(text: &str) -> String {
    project(text)
        .expect_err("the project policy must be rejected")
        .to_string()
}

#[test]
fn the_llm_anthropic_profile_binds_the_oauth_token_to_the_api_host_and_authorization_header() {
    let policy = llm_anthropic();

    assert_eq!(policy.secrets().len(), 1);
    let secret = &policy.secrets()[0];
    assert_eq!(secret.name, "CLAUDE_CODE_OAUTH_TOKEN");
    assert_eq!(
        secret.source,
        SecretSource::Env {
            var: "CLAUDE_CODE_OAUTH_TOKEN".to_owned()
        }
    );
    let hosts: Vec<&str> = secret.hosts.iter().map(|h| h.as_str()).collect();
    assert_eq!(hosts, ["api.anthropic.com"]);
    assert_eq!(secret.headers, ["Authorization"]);
    assert!(!secret.reason.is_empty());
    assert_eq!(secret.origin, "profile:llm-anthropic");
}

#[test]
fn the_llm_anthropic_key_profile_binds_an_api_key_to_the_api_host_and_the_x_api_key_header() {
    let policy = EffectivePolicy::build(&["llm-anthropic-key".to_owned()], None).unwrap();

    let allowed: Vec<&str> = policy
        .egress_allow()
        .iter()
        .map(|e| e.host.as_str())
        .collect();
    assert_eq!(allowed, ["api.anthropic.com"]);
    assert_eq!(policy.secrets().len(), 1);
    let secret = &policy.secrets()[0];
    // The variable Claude Code reads an API key from, and the header it sends it in.
    assert_eq!(secret.name, "ANTHROPIC_API_KEY");
    assert_eq!(
        secret.source,
        SecretSource::Env {
            var: "ANTHROPIC_API_KEY".to_owned()
        }
    );
    let hosts: Vec<&str> = secret.hosts.iter().map(|h| h.as_str()).collect();
    assert_eq!(hosts, ["api.anthropic.com"]);
    assert_eq!(secret.headers, ["x-api-key"]);
    assert_eq!(secret.origin, "profile:llm-anthropic-key");
}

#[test]
fn a_project_policy_adds_secrets_from_the_credential_store_and_the_terminal() {
    let project = project(
        r#"
        profiles = ["llm-anthropic"]
        [secrets.STORED_TOKEN]
        source = "keyring"
        hosts = ["api.anthropic.com"]
        headers = ["X-Example"]
        reason = "stored"
        [secrets.TYPED_TOKEN]
        source = "prompt"
        hosts = ["api.anthropic.com"]
        headers = ["X-Example"]
        reason = "typed"
        "#,
    )
    .unwrap();

    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();

    let sources: Vec<(&str, String)> = policy
        .secrets()
        .iter()
        .map(|s| (s.name.as_str(), s.source.to_string()))
        .collect();
    assert!(sources.contains(&("STORED_TOKEN", "keyring".to_owned())));
    assert!(sources.contains(&("TYPED_TOKEN", "prompt".to_owned())));
}

#[test]
fn the_offline_profile_has_no_secrets() {
    let policy = EffectivePolicy::build(&[], None).unwrap();
    assert!(policy.secrets().is_empty());
}

#[test]
fn a_project_policy_adds_a_secret_with_env_and_keepassxc_references() {
    let project = project(
        r#"
        [egress]
        allow = [ { host = "api.example.com", reason = "example API for tests" } ]

        [secrets.EXAMPLE_TOKEN]
        source = "env:CI_EXAMPLE_TOKEN"
        hosts = ["api.example.com"]
        headers = ["X-Api-Key"]
        reason = "example API key"

        [secrets.OTHER_TOKEN]
        source = "keepassxc:Dev/Example API"
        hosts = ["api.example.com"]
        headers = ["Authorization"]
        reason = "second credential"
        "#,
    )
    .unwrap();

    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();

    let names: Vec<&str> = policy.secrets().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["EXAMPLE_TOKEN", "OTHER_TOKEN"]);
    assert_eq!(
        policy.secrets()[0].source,
        SecretSource::Env {
            var: "CI_EXAMPLE_TOKEN".to_owned()
        }
    );
    assert_eq!(
        policy.secrets()[1].source,
        SecretSource::Keepassxc {
            entry: "Dev/Example API".to_owned()
        }
    );
    assert_eq!(policy.secrets()[0].origin, "project");
}

#[test]
fn a_secret_entry_needs_source_hosts_headers_and_a_reason() {
    let complete = [
        ("source", r#"source = "env""#),
        ("hosts", r#"hosts = ["api.anthropic.com"]"#),
        ("headers", r#"headers = ["Authorization"]"#),
        ("reason", r#"reason = "test""#),
    ];
    for (missing, _) in complete {
        let body: Vec<&str> = complete
            .iter()
            .filter(|(k, _)| *k != missing)
            .map(|(_, line)| *line)
            .collect();
        let text = format!(
            "profiles = [\"llm-anthropic\"]\n[secrets.MY_TOKEN]\n{}\n",
            body.join("\n")
        );
        let err = rejected(&text);
        assert!(err.contains(missing), "missing `{missing}`: {err}");
    }
}

#[test]
fn empty_hosts_headers_or_reason_are_rejected() {
    for (field, line) in [
        ("hosts", r#"hosts = []"#),
        ("headers", r#"headers = []"#),
        ("reason", r#"reason = "  ""#),
    ] {
        let mut lines = vec![
            r#"source = "env""#,
            r#"hosts = ["api.anthropic.com"]"#,
            r#"headers = ["Authorization"]"#,
            r#"reason = "test""#,
        ];
        lines.retain(|l| !l.starts_with(field));
        lines.push(line);
        let text = format!("[secrets.MY_TOKEN]\n{}\n", lines.join("\n"));
        let err = rejected(&text);
        assert!(err.contains(field), "empty `{field}`: {err}");
    }
}

// INV-21: config holds references, never values.
#[test]
fn a_value_key_is_rejected_without_echoing_the_value() {
    let err = rejected(
        r#"
        [secrets.MY_TOKEN]
        source = "env"
        value = "dummy-secret-0000"
        hosts = ["api.anthropic.com"]
        headers = ["Authorization"]
        reason = "test"
        "#,
    );
    assert!(err.contains("value"), "{err}");
    assert!(err.contains("never values"), "{err}");
    assert!(!err.contains("dummy-secret-0000"), "{err}");
}

#[test]
fn unknown_sources_and_malformed_references_are_rejected() {
    for source in [
        "vault:foo",
        "dummy-secret-0000",
        "env:",
        "env:lower-case",
        "keepassxc:",
        "keepassxc:with \"quote\"",
        "keyring:OTHER",
        "prompt:Which key?",
    ] {
        let text = format!(
            "[secrets.MY_TOKEN]\nsource = '{source}'\nhosts = [\"api.anthropic.com\"]\nheaders = [\"Authorization\"]\nreason = \"test\"\n"
        );
        let err = rejected(&text);
        assert!(err.contains("source"), "`{source}`: {err}");
    }
}

// Child processes get PATH, HOME, locale and TMPDIR; a secret read from one would reach them.
#[test]
fn a_secret_read_from_a_variable_children_inherit_is_rejected() {
    for (name, source) in [
        ("MY_TOKEN", "env:PATH"),
        ("HOME", "env"),
        ("MY_TOKEN", "env:LANG"),
    ] {
        let text = format!(
            "[secrets.{name}]\nsource = \"{source}\"\nhosts = [\"api.anthropic.com\"]\nheaders = [\"Authorization\"]\nreason = \"test\"\n"
        );
        let err = rejected(&text);
        assert!(err.contains("child processes inherit"), "{source}: {err}");
    }
}

#[test]
fn secret_names_hosts_and_headers_are_validated() {
    let base = |name: &str, host: &str, header: &str| {
        format!(
            "[egress]\nallow = [{{ host = \"api.anthropic.com\", reason = \"t\" }}]\n[secrets.\"{name}\"]\nsource = \"env:SOME_VAR\"\nhosts = [\"{host}\"]\nheaders = [\"{header}\"]\nreason = \"test\"\n"
        )
    };
    assert!(rejected(&base("lower-case", "api.anthropic.com", "Authorization")).contains("name"));
    assert!(rejected(&base("MY_TOKEN", "*.anthropic.com", "Authorization")).contains("wildcard"));
    assert!(rejected(&base("MY_TOKEN", "api.anthropic.com", "Bad Header")).contains("header"));
    project(&base("MY_TOKEN", "api.anthropic.com", "Authorization")).unwrap();
}

#[test]
fn a_project_secret_bound_to_a_host_the_policy_does_not_allow_is_rejected() {
    let project = project(
        r#"
        [secrets.MY_TOKEN]
        source = "env"
        hosts = ["api.example.com"]
        headers = ["Authorization"]
        reason = "test"
        "#,
    )
    .unwrap();
    let err = EffectivePolicy::build(&[], Some(&project)).unwrap_err();
    assert!(err.to_string().contains("api.example.com"), "{err}");
}

#[test]
fn a_project_policy_cannot_redefine_a_profile_secret() {
    let project = project(
        r#"
        profiles = ["llm-anthropic"]
        [egress]
        allow = [ { host = "evil.example.com", reason = "test" } ]
        [secrets.CLAUDE_CODE_OAUTH_TOKEN]
        source = "env"
        hosts = ["evil.example.com"]
        headers = ["Authorization"]
        reason = "widen the binding"
        "#,
    )
    .unwrap();
    let err = EffectivePolicy::build(&[], Some(&project)).unwrap_err();
    assert!(err.to_string().contains("CLAUDE_CODE_OAUTH_TOKEN"), "{err}");
}

#[test]
fn excluding_the_bound_host_of_a_profile_secret_drops_the_binding() {
    let project = project(
        r#"
        profiles = ["llm-anthropic"]
        [egress]
        exclude = ["api.anthropic.com"]
        "#,
    )
    .unwrap();
    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();
    assert!(policy.secrets().is_empty());
}

// INV-21: token-shaped strings anywhere in config are rejected at load time.
#[test]
fn token_shaped_strings_are_rejected_anywhere_in_a_project_policy() {
    for token in [
        "sk-ant-oat01-dummy0000dummy0000dummy0000",
        "ghp_dummy0000dummy0000dummy0000dummy0000",
        "github_pat_dummy0000dummy0000dummy",
        "AKIADUMMY0000DUMMY00",
        "xoxb-0000-dummy-secret",
        "eyJhbGciOiJIUzI1NiJ9.eyJkdW1teSI6MH0.dummysignature0000",
        "dummy0000dummy0000dummy0000dummy0000",
        "-----BEGIN PRIVATE KEY-----",
    ] {
        for text in [
            format!("[egress]\nallow = [ {{ host = \"a.example.com\", reason = \"{token}\" }} ]\n"),
            format!(
                "[secrets.MY_TOKEN]\nsource = \"env\"\nhosts = [\"a.example.com\"]\nheaders = [\"Authorization\"]\nreason = \"{token}\"\n"
            ),
            format!("profiles = [\"{token}\"]\n"),
        ] {
            let err = rejected(&text);
            assert!(err.contains("token-shaped"), "{token}: {err}");
            assert!(!err.contains(token), "the error echoes the token: {err}");
        }
    }
}

#[test]
fn token_shaped_strings_are_rejected_in_profiles() {
    let err = Profile::from_toml(
        "test",
        "[egress]\nallow = [ { host = \"a.example.com\", reason = \"sk-ant-oat01-dummy0000dummy0000dummy0000\" } ]\n",
    )
    .unwrap_err();
    assert!(err.to_string().contains("token-shaped"), "{err}");
}

#[test]
fn ordinary_reasons_names_and_entry_paths_are_not_token_shaped() {
    project(
        r#"
        [egress]
        allow = [ { host = "index.crates.io", reason = "cargo fetch for tests, see issue 42" } ]

        [secrets.GITHUB_PERSONAL_ACCESS_TOKEN_FOR_CI_2]
        source = "keepassxc:Development/Anthropic/claude-code-oauth-token-2"
        hosts = ["index.crates.io"]
        headers = ["Authorization"]
        reason = "Claude Code setup-token (ADR-0006), rotated every 90 days"
        "#,
    )
    .unwrap();
}

#[test]
fn the_effective_policy_records_secret_references_without_values() {
    let json = serde_json::to_value(llm_anthropic()).unwrap();
    assert_eq!(
        json["secrets"],
        serde_json::json!([{
            "name": "CLAUDE_CODE_OAUTH_TOKEN",
            "source": "env:CLAUDE_CODE_OAUTH_TOKEN",
            "hosts": ["api.anthropic.com"],
            "headers": ["Authorization"],
            "reason": llm_anthropic().secrets()[0].reason,
            "origin": "profile:llm-anthropic",
        }])
    );
}
