//! L1: the policy loader (INV-10, INV-12, INV-14, INV-15) through its public interface.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::{EffectivePolicy, PolicyError, Profile, ProjectPolicy, profile_names};

fn hosts(policy: &EffectivePolicy) -> Vec<&str> {
    policy
        .egress_allow()
        .iter()
        .map(|e| e.host.as_str())
        .collect()
}

fn project_with_allow(entry: &str) -> Result<ProjectPolicy, PolicyError> {
    ProjectPolicy::from_toml(&format!("[egress]\nallow = [ {entry} ]\n"))
}

fn rejected_host(host: &str) -> String {
    let err = project_with_allow(&format!(r#"{{ host = "{host}", reason = "test" }}"#))
        .expect_err(&format!("`{host}` must be rejected"));
    err.to_string()
}

#[test]
fn without_any_profile_the_effective_policy_is_offline() {
    let policy = EffectivePolicy::build(&[], None).unwrap();

    assert_eq!(policy.profiles(), ["offline"]);
    assert!(policy.egress_allow().is_empty());
    assert!(!policy.tls_interception());
}

#[test]
fn the_llm_anthropic_profile_allows_only_the_anthropic_api() {
    let policy = EffectivePolicy::build(&["llm-anthropic".to_owned()], None).unwrap();

    assert_eq!(policy.profiles(), ["llm-anthropic"]);
    assert_eq!(hosts(&policy), ["api.anthropic.com"]);
    assert_eq!(policy.egress_allow()[0].origin, "profile:llm-anthropic");
    assert!(!policy.egress_allow()[0].reason.is_empty());
}

#[test]
fn every_builtin_profile_loads() {
    for name in profile_names() {
        Profile::builtin(name).unwrap();
    }
    assert!(profile_names().any(|n| n == "offline"));
    assert!(profile_names().any(|n| n == "llm-anthropic"));
}

#[test]
fn an_unknown_profile_is_rejected() {
    let err = EffectivePolicy::build(&["everything".to_owned()], None).unwrap_err();
    assert!(
        err.to_string().contains("unknown profile `everything`"),
        "{err}"
    );
}

#[test]
fn a_project_policy_selects_profiles_and_adds_entries_with_a_reason() {
    let project = ProjectPolicy::from_toml(
        r#"
        profiles = ["llm-anthropic"]

        [egress]
        allow = [
          { host = "index.crates.io", reason = "cargo fetch for tests" },
        ]
        "#,
    )
    .unwrap();

    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();

    assert_eq!(policy.profiles(), ["llm-anthropic"]);
    assert_eq!(hosts(&policy), ["api.anthropic.com", "index.crates.io"]);
    let crates = &policy.egress_allow()[1];
    assert_eq!(crates.origin, "project");
    assert_eq!(crates.reason, "cargo fetch for tests");
}

#[test]
fn command_line_and_project_profiles_are_merged_without_duplicates() {
    let project =
        ProjectPolicy::from_toml("profiles = [\"llm-anthropic\", \"offline\"]\n").unwrap();

    let policy = EffectivePolicy::build(&["llm-anthropic".to_owned()], Some(&project)).unwrap();

    assert_eq!(policy.profiles(), ["llm-anthropic", "offline"]);
    assert_eq!(hosts(&policy), ["api.anthropic.com"]);
}

#[test]
fn a_project_policy_selecting_an_unknown_profile_is_rejected() {
    let project = ProjectPolicy::from_toml("profiles = [\"everything\"]\n").unwrap();
    let err = EffectivePolicy::build(&[], Some(&project)).unwrap_err();
    assert!(
        err.to_string().contains("unknown profile `everything`"),
        "{err}"
    );
}

// INV-10, INV-14: hostname rules only.

#[test]
fn wildcards_are_rejected_at_load_time() {
    for host in ["*.example.com", "*", "api.*.example.com"] {
        assert!(rejected_host(host).contains("wildcard"), "{host}");
    }
}

#[test]
fn ip_addresses_and_cidr_ranges_are_rejected_at_load_time() {
    for host in [
        "1.1.1.1",
        "127.0.0.1",
        "10.0.0.0/8",
        "::1",
        "[2001:db8::1]",
        "2001:db8::/32",
    ] {
        let message = rejected_host(host);
        assert!(
            message.contains("IP addresses") || message.contains("CIDR"),
            "{host}: {message}"
        );
    }
}

#[test]
fn all_is_rejected_at_load_time() {
    for host in ["all", "ALL"] {
        assert!(rejected_host(host).contains("default-deny"), "{host}");
    }
}

#[test]
fn a_blanket_dns_allow_is_rejected_at_load_time() {
    for host in ["allow@dns", "allow@all"] {
        assert!(rejected_host(host).contains("allow@dns"), "{host}");
    }
    // A bare `dns` is not a hostname rule either.
    rejected_host("dns");
}

#[test]
fn anything_but_a_bare_lowercase_hostname_is_rejected() {
    for host in [
        "",
        "localhost",
        "https://api.example.com",
        "api.example.com:443",
        "API.example.com",
        "-bad.example.com",
        "bad..example.com",
        "api.example.com.",
        "exa mple.com",
    ] {
        rejected_host(host);
    }
}

#[test]
fn a_valid_hostname_is_accepted() {
    let project = project_with_allow(r#"{ host = "index.crates.io", reason = "cargo" }"#).unwrap();
    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();
    assert_eq!(hosts(&policy), ["index.crates.io"]);
}

// INV-12: every allow entry carries a reason.

#[test]
fn an_allow_entry_without_a_reason_is_rejected() {
    for entry in [
        r#"{ host = "index.crates.io" }"#,
        r#"{ host = "index.crates.io", reason = "" }"#,
        r#"{ host = "index.crates.io", reason = "   " }"#,
    ] {
        let err = project_with_allow(entry).unwrap_err().to_string();
        assert!(err.contains("non-empty `reason`"), "{entry}: {err}");
    }
}

#[test]
fn a_profile_entry_without_a_reason_is_rejected() {
    let err = Profile::from_toml(
        "test",
        "[egress]\nallow = [ { host = \"api.example.com\" } ]\n",
    )
    .unwrap_err();
    assert!(err.to_string().contains("non-empty `reason`"), "{err}");
}

// INV-10: unknown keys are errors, so a typo never silently weakens a policy.

#[test]
fn unknown_keys_are_rejected_in_project_policies() {
    for text in [
        "profile = [\"offline\"]\n",
        "[egress]\nalow = []\n",
        "[egress]\nallow = [ { host = \"a.example.com\", reason = \"x\", port = 443 } ]\n",
        "[network]\nallow = []\n",
        "tls_interception = false\n",
        "[egress]\ntls_interception = false\n",
    ] {
        let err = ProjectPolicy::from_toml(text).unwrap_err().to_string();
        assert!(err.contains("unknown field"), "{text}: {err}");
    }
}

#[test]
fn unknown_keys_are_rejected_in_profiles() {
    let err = Profile::from_toml("test", "resolve_all = true\n[egress]\nallow = []\n").unwrap_err();
    assert!(err.to_string().contains("unknown field"), "{err}");
}

#[test]
fn malformed_toml_is_rejected() {
    assert!(ProjectPolicy::from_toml("profiles = [").is_err());
}

// INV-15: TLS interception whenever a hostname is allowed.

#[test]
fn tls_interception_is_enabled_whenever_a_hostname_is_allowed() {
    let offline = EffectivePolicy::build(&["offline".to_owned()], None).unwrap();
    assert!(!offline.tls_interception());

    let llm = EffectivePolicy::build(&["llm-anthropic".to_owned()], None).unwrap();
    assert!(llm.tls_interception());

    let project = project_with_allow(r#"{ host = "index.crates.io", reason = "cargo" }"#).unwrap();
    let project_only = EffectivePolicy::build(&[], Some(&project)).unwrap();
    assert!(project_only.tls_interception());
}

// INV-12: a project policy narrows, it never widens a profile's restrictions.

#[test]
fn a_project_policy_can_narrow_a_profile() {
    let project = ProjectPolicy::from_toml(
        r#"
        profiles = ["llm-anthropic"]
        [egress]
        exclude = ["api.anthropic.com"]
        "#,
    )
    .unwrap();

    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();

    assert_eq!(policy.profiles(), ["llm-anthropic"]);
    assert!(policy.egress_allow().is_empty());
    assert!(!policy.tls_interception());
}

#[test]
fn narrowing_a_host_no_profile_allows_is_rejected() {
    let project =
        ProjectPolicy::from_toml("[egress]\nexclude = [\"api.anthropic.com\"]\n").unwrap();
    let err = EffectivePolicy::build(&[], Some(&project)).unwrap_err();
    assert!(
        err.to_string().contains("no selected profile allows"),
        "{err}"
    );
}

#[test]
fn a_host_cannot_be_both_added_and_excluded() {
    let err = ProjectPolicy::from_toml(
        r#"
        [egress]
        allow = [ { host = "index.crates.io", reason = "cargo" } ]
        exclude = ["index.crates.io"]
        "#,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("both allowed and excluded"),
        "{err}"
    );
}

#[test]
fn exclusions_are_validated_like_allow_entries() {
    let err = ProjectPolicy::from_toml("[egress]\nexclude = [\"*.anthropic.com\"]\n").unwrap_err();
    assert!(err.to_string().contains("wildcard"), "{err}");
}
