//! L1: the built-in `amp-forwarder` profile (issue #30, ADR-0012, INV-10, INV-12, INV-15)
//! through the policy loader's public interface. AMP's only egress is the host-service entry to
//! its forwarder on the pod's loopback: no hostname (so no `api.anthropic.com`) and no secret
//! binding, because the agent in the box holds a dummy model key.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::{EffectivePolicy, ProjectPolicy};

const AMP: &str = "amp-forwarder";

fn amp(project: Option<&ProjectPolicy>) -> EffectivePolicy {
    EffectivePolicy::build(&[AMP.to_owned()], project).unwrap()
}

#[test]
fn amp_forwarder_alone_opens_only_the_forwarder_host_service() {
    let json = serde_json::to_value(amp(None)).unwrap();

    assert_eq!(
        json,
        serde_json::json!({
            "profiles": ["amp-forwarder"],
            "project_policy": null,
            "egress_allow": [],
            "host_service": {
                "port": 8443,
                "upstream_ca": "file:/var/run/amp/forwarder/ca.pem",
                "reason": "AMP model forwarder on the pod's loopback; the agent holds a dummy key",
                "origin": "profile:amp-forwarder",
            },
            "tls_interception": true,
            "secrets": [],
        })
    );
}

#[test]
fn a_project_policy_adds_a_hostname_next_to_the_forwarder() {
    let project = ProjectPolicy::from_toml(
        "profiles = [\"amp-forwarder\"]\n\
         [egress]\nallow = [ { host = \"index.crates.io\", reason = \"cargo fetch\" } ]\n",
    )
    .unwrap();
    let json = serde_json::to_value(EffectivePolicy::build(&[], Some(&project)).unwrap()).unwrap();

    assert_eq!(json["profiles"], serde_json::json!(["amp-forwarder"]));
    assert_eq!(
        json["egress_allow"],
        serde_json::json!([
            { "host": "index.crates.io", "reason": "cargo fetch", "origin": "project" },
        ])
    );
    // The profile's host service is unchanged and still the only path to the host.
    assert_eq!(
        json["host_service"],
        serde_json::json!({
            "port": 8443,
            "upstream_ca": "file:/var/run/amp/forwarder/ca.pem",
            "reason": "AMP model forwarder on the pod's loopback; the agent holds a dummy key",
            "origin": "profile:amp-forwarder",
        })
    );
    assert_eq!(json["tls_interception"], true);
    assert_eq!(json["secrets"], serde_json::json!([]));
}

#[test]
fn a_project_policy_selecting_amp_forwarder_cannot_add_a_host_service() {
    // INV-12: only a reviewed profile opens a path to the host, so a project policy cannot add a
    // second service or replace the forwarder's port or CA.
    let err = ProjectPolicy::from_toml(
        "profiles = [\"amp-forwarder\"]\n\
         [host_service]\nport = 9443\nupstream_ca = \"file:/tmp/other-ca.pem\"\n\
         reason = \"another service\"\n",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("host_service"), "{err}");
    assert!(err.contains("profile"), "{err}");
}

#[test]
fn amp_forwarder_is_a_listed_built_in_profile() {
    assert!(microbox::profile_names().any(|name| name == AMP));
    // Selected by name, from the command line or a project policy, like any built-in profile.
    let project = ProjectPolicy::from_toml("profiles = [\"amp-forwarder\"]\n").unwrap();
    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();
    assert_eq!(policy.profiles(), [AMP]);
}

#[test]
fn amp_forwarder_does_not_allow_the_anthropic_api() {
    // Model calls leave the box only through the forwarder; a direct call is denied.
    let policy = amp(None);
    assert!(
        policy
            .egress_allow()
            .iter()
            .all(|entry| entry.host.as_str() != "api.anthropic.com")
    );
    assert!(policy.secrets().is_empty());
}
