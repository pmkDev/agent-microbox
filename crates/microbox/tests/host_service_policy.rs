//! L1: the host-service entry (ADR-0012, INV-10, INV-12, INV-14) through the policy loader's
//! public interface. A profile may open exactly one service on the host's loopback, reached by
//! the box as `host.microsandbox.internal:<port>`; nothing else about the host becomes
//! reachable, and no project policy can open it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::{EffectivePolicy, HOST_SERVICE_NAME, Profile, ProjectPolicy};

const CA: &str = "file:/etc/microbox/host-service/ca.pem";

fn profile(name: &str, text: &str) -> Result<Profile, String> {
    Profile::from_toml(name, text).map_err(|e| e.to_string())
}

fn host_service(port: &str, ca: &str, reason: &str) -> String {
    format!("[host_service]\nport = {port}\nupstream_ca = \"{ca}\"\nreason = \"{reason}\"\n")
}

fn forwarder() -> Profile {
    profile(
        "forwarder",
        &host_service("8443", CA, "model forwarder on the pod's loopback"),
    )
    .unwrap()
}

fn rejected_profile(text: &str) -> String {
    profile("test", text).expect_err(&format!("must be rejected:\n{text}"))
}

#[test]
fn a_profile_opens_one_host_service_with_port_ca_and_reason() {
    let policy = EffectivePolicy::from_profiles(vec![forwarder()], None).unwrap();

    let service = policy.host_service().expect("the host service");
    assert_eq!(service.port, 8443);
    assert_eq!(
        service.upstream_ca.path(),
        std::path::Path::new("/etc/microbox/host-service/ca.pem")
    );
    assert_eq!(service.reason, "model forwarder on the pod's loopback");
    assert_eq!(service.origin, "profile:forwarder");
    // It opens no hostname: the box reaches the service by the runtime's host alias only.
    assert!(policy.egress_allow().is_empty());
    assert_eq!(policy.profiles(), ["forwarder"]);
}

#[test]
fn the_host_service_is_reached_as_the_runtimes_host_alias() {
    assert_eq!(HOST_SERVICE_NAME, "host.microsandbox.internal");
}

#[test]
fn a_host_service_turns_tls_interception_on() {
    // The runtime terminates TLS on the service port to verify the upstream against the
    // configured CA (INV-15 applies to the host service like to an allowed hostname).
    let policy = EffectivePolicy::from_profiles(vec![forwarder()], None).unwrap();
    assert!(policy.tls_interception());
}

#[test]
fn among_the_built_in_profiles_only_amp_forwarder_opens_a_host_service() {
    for name in microbox::profile_names() {
        let policy = EffectivePolicy::build(&[name.to_owned()], None).unwrap();
        assert_eq!(
            policy.host_service().is_some(),
            name == "amp-forwarder",
            "profile {name}"
        );
    }
}

#[test]
fn the_host_service_is_recorded_in_the_effective_policy() {
    let policy = EffectivePolicy::from_profiles(vec![forwarder()], None).unwrap();
    let json = serde_json::to_value(&policy).unwrap();
    assert_eq!(
        json["host_service"],
        serde_json::json!({
            "port": 8443,
            "upstream_ca": CA,
            "reason": "model forwarder on the pod's loopback",
            "origin": "profile:forwarder",
        })
    );

    // Absent when no profile opens one, so existing records keep their shape (INV-51).
    let offline = serde_json::to_value(EffectivePolicy::build(&[], None).unwrap()).unwrap();
    assert!(offline.get("host_service").is_none(), "{offline}");
}

#[test]
fn a_host_service_needs_a_non_empty_reason() {
    for text in [
        format!("[host_service]\nport = 8443\nupstream_ca = \"{CA}\"\n"),
        host_service("8443", CA, ""),
        host_service("8443", CA, "   "),
    ] {
        let err = rejected_profile(&text);
        assert!(err.contains("reason"), "{err}");
    }
}

#[test]
fn a_host_service_needs_a_valid_port() {
    for port in ["0", "-1", "65536", "\"8443\"", "8443.0"] {
        let err = rejected_profile(&host_service(port, CA, "test"));
        assert!(err.contains("port"), "port {port}: {err}");
    }
    let err = rejected_profile(&format!(
        "[host_service]\nupstream_ca = \"{CA}\"\nreason = \"test\"\n"
    ));
    assert!(err.contains("port"), "{err}");
}

#[test]
fn ports_that_would_widen_dns_or_https_are_rejected() {
    // A host-group TCP rule on 53 or 853 lets DNS over TCP or TLS reach the runtime's resolver
    // for every name (INV-14); 443 is the port of intercepted HTTPS to allowed hostnames.
    for port in ["53", "853", "443"] {
        let err = rejected_profile(&host_service(port, CA, "test"));
        assert!(err.contains(&format!("port {port}")), "port {port}: {err}");
    }
    for port in ["1", "8080", "65535"] {
        profile("test", &host_service(port, CA, "test")).unwrap();
    }
}

#[test]
fn a_host_service_needs_a_ca_file_reference_never_inline_pem() {
    let missing = rejected_profile("[host_service]\nport = 8443\nreason = \"test\"\n");
    assert!(missing.contains("upstream_ca"), "{missing}");

    for ca in [
        "/etc/microbox/ca.pem",
        "file:",
        "file:relative/ca.pem",
        "file:/etc/../root/ca.pem",
        "env:MICROBOX_CA",
        "https://example.com/ca.pem",
    ] {
        let err = rejected_profile(&host_service("8443", ca, "test"));
        assert!(err.contains("upstream_ca"), "{ca}: {err}");
    }

    // Inline PEM is rejected before the schema runs, and the error does not quote it (INV-21).
    let pem = "-----BEGIN CERTIFICATE-----\\nMIIB\\n-----END CERTIFICATE-----";
    let err = rejected_profile(&host_service("8443", pem, "test"));
    assert!(err.contains("token-shaped"), "{err}");
    assert!(!err.contains("BEGIN"), "{err}");
}

#[test]
fn a_host_service_names_no_host_or_address() {
    for extra in [
        "host = \"host.microsandbox.internal\"",
        "host = \"127.0.0.1\"",
        "ip = \"127.0.0.1\"",
        "cidr = \"127.0.0.0/8\"",
        "ports = [8443, 8444]",
    ] {
        let text = format!("{}{extra}\n", host_service("8443", CA, "test"));
        let err = rejected_profile(&text);
        assert!(err.contains("unknown field"), "{extra}: {err}");
    }
}

#[test]
fn a_project_policy_cannot_open_a_host_service() {
    // INV-12: a project policy only selects, narrows and adds hostnames; a path to the host is
    // opened only by a reviewed profile.
    let err = ProjectPolicy::from_toml(&host_service("8443", CA, "test")).unwrap_err();
    let err = err.to_string();
    assert!(err.contains("host_service"), "{err}");
    assert!(err.contains("profile"), "{err}");
}

#[test]
fn two_profiles_cannot_both_open_a_host_service() {
    let other = profile("other", &host_service("9443", CA, "another service")).unwrap();
    let err = EffectivePolicy::from_profiles(vec![forwarder(), other], None).unwrap_err();
    let err = err.to_string();
    assert!(err.contains("host service"), "{err}");
    assert!(err.contains("forwarder"), "{err}");
}

#[test]
fn the_host_alias_is_never_an_egress_hostname() {
    // The host is reached only through the typed entry, never by a hostname rule.
    for host in [
        HOST_SERVICE_NAME,
        "microsandbox.internal",
        "other.microsandbox.internal",
    ] {
        let entry = format!("[egress]\nallow = [ {{ host = \"{host}\", reason = \"test\" }} ]\n");
        let err = ProjectPolicy::from_toml(&entry).unwrap_err().to_string();
        assert!(err.contains("host_service"), "{host}: {err}");
        let err = rejected_profile(&entry);
        assert!(err.contains("host_service"), "{host}: {err}");
        let exclude = format!("[egress]\nexclude = [\"{host}\"]\n");
        let err = ProjectPolicy::from_toml(&exclude).unwrap_err().to_string();
        assert!(err.contains("host_service"), "{host}: {err}");
    }
}

#[test]
fn no_secret_can_be_bound_to_the_host_service() {
    // No placeholder substitution on the host service: a binding to the host alias is rejected
    // in profiles and project policies alike.
    let secret = format!(
        "[secrets.FORWARDER_TOKEN]\nsource = \"env\"\nhosts = [\"{HOST_SERVICE_NAME}\"]\n\
         headers = [\"Authorization\"]\nreason = \"test\"\n"
    );
    let err = ProjectPolicy::from_toml(&secret).unwrap_err().to_string();
    assert!(err.contains("host_service"), "{err}");
    let with_service = format!("{}\n{secret}", host_service("8443", CA, "test"));
    let err = rejected_profile(&with_service);
    assert!(err.contains("host_service"), "{err}");
}

#[test]
fn a_project_policy_merges_with_a_host_service_profile_without_changing_it() {
    let project = ProjectPolicy::from_toml(
        "[egress]\nallow = [ { host = \"index.crates.io\", reason = \"cargo fetch\" } ]\n",
    )
    .unwrap();
    let policy = EffectivePolicy::from_profiles(vec![forwarder()], Some(&project)).unwrap();
    assert_eq!(policy.host_service().unwrap().port, 8443);
    assert_eq!(policy.egress_allow()[0].host.as_str(), "index.crates.io");
}

#[test]
fn profiles_selected_by_the_project_policy_are_merged_after_the_given_ones() {
    let project = ProjectPolicy::from_toml("profiles = [\"llm-anthropic\"]\n").unwrap();
    let policy = EffectivePolicy::from_profiles(vec![forwarder()], Some(&project)).unwrap();
    assert_eq!(policy.profiles(), ["forwarder", "llm-anthropic"]);
    assert!(policy.host_service().is_some());
    assert_eq!(policy.egress_allow()[0].host.as_str(), "api.anthropic.com");
}
